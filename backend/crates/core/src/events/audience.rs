//! Quem recebe cada evento do SSE (ADR 019).
//!
//! O barramento é global; cada conexão filtra o que entrega: evento de área
//! só a quem tem acesso a ela, evento `user:*` e pedido de aprovação da IA só
//! ao próprio usuário. O acesso acompanha a sessão — quando chega o
//! `user:access_updated` deste usuário, o filtro passa a valer o novo acesso
//! sem reconectar. Sessão encerrada é definitiva: esta conexão não recebe mais
//! nada, e quem a serve a fecha ([`EventAudience::is_revoked`]).

use crate::{
    areas::{Area, AreaPolicies},
    events::DomainEvent,
    roles::{AreaAccess, ACCESS_UPDATED_EVENT, USER_EVENT_PREFIX},
};

/// Prefixos dos eventos de um usuário só, dono do `userId` do payload. O pedido
/// de aprovação da IA leva o resumo da ação que ela propôs numa conversa: é
/// tão pessoal quanto a conversa.
const PERSONAL_PREFIXES: [&str; 2] = [USER_EVENT_PREFIX, "ai:approval_"];

/// O acesso novo que o evento traz para o usuário; `None` quando ele trata de
/// outra coisa ou de outra pessoa.
#[must_use]
pub fn access_change_for(event: &DomainEvent, user_id: i64) -> Option<AreaAccess> {
    if event.event_type != ACCESS_UPDATED_EVENT || owner_of(event) != Some(user_id) {
        return None;
    }
    let role = event.payload.get("role")?.as_str()?;
    AreaAccess::from_stored(role, event.payload.get("areaRoles")).ok()
}

/// Campo do aviso de fim de sessão com a única que continua: a de quem trocou a
/// própria senha. As conexões dela também fecham — uma pode ser de uma cópia do
/// token —, mas sem o aviso: a tela verdadeira reconecta com o token novo, e a
/// cópia é recusada.
pub const KEPT_SESSION_FIELD: &str = "keptSession";

/// O aviso é de uma troca de senha feita por esta sessão?
fn keeps_session(event: &DomainEvent, session_id: Option<&str>) -> bool {
    let kept = event
        .payload
        .get(KEPT_SESSION_FIELD)
        .and_then(serde_json::Value::as_str);
    kept.is_some() && kept == session_id
}

fn owner_of(event: &DomainEvent) -> Option<i64> {
    event.payload.get("userId")?.as_i64()
}

pub struct EventAudience {
    user_id: Option<i64>,
    session_id: Option<String>,
    /// Fechar sem avisar: o token desta conexão já não vale.
    closed: bool,
    access: AreaAccess,
    policies: AreaPolicies,
}

impl EventAudience {
    #[must_use]
    pub const fn new(user_id: Option<i64>, access: AreaAccess, policies: AreaPolicies) -> Self {
        Self {
            user_id,
            session_id: None,
            closed: false,
            access,
            policies,
        }
    }

    /// A sessão do login que abriu esta conexão — ver [`KEPT_SESSION_FIELD`].
    #[must_use]
    pub fn of_session(mut self, session_id: Option<&str>) -> Self {
        self.session_id = session_id.map(str::to_owned);
        self
    }

    /// Troca o acesso pelo do banco — para quem pode ter perdido um
    /// `user:access_updated` no caminho. Sessão encerrada não volta: o acesso
    /// da conta segue valendo para quem entrar de novo, não para esta conexão.
    pub fn set_access(&mut self, access: AreaAccess) {
        if !self.is_revoked() {
            self.access = access;
        }
    }

    /// O token desta conexão não vale mais: feche-a.
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        self.closed || self.access.is_revoked()
    }

    /// O evento pode ir a esta conexão? Atualiza o acesso quando o evento é a
    /// mudança de acesso deste usuário.
    pub fn admits(&mut self, event: &DomainEvent) -> bool {
        if self.is_revoked() {
            return false;
        }
        if PERSONAL_PREFIXES
            .iter()
            .any(|prefix| event.event_type.starts_with(prefix))
        {
            let Some(user_id) = self.user_id else {
                return false;
            };
            if let Some(access) = access_change_for(event, user_id) {
                if keeps_session(event, self.session_id.as_deref()) {
                    self.closed = true;
                    return false;
                }
                self.access = access;
            }
            return owner_of(event) == Some(user_id);
        }
        let area = self.policies.area_of_event(&event.event_type);
        // Um evento do Núcleo pode tratar de outra área (a tarefa agendada de
        // uma ferramenta dela): o `area` do payload também precisa valer.
        let about = event
            .payload
            .get("area")
            .and_then(serde_json::Value::as_str)
            .and_then(|id| Area::ALL.into_iter().find(|area| area.id() == id));
        [Some(area), about]
            .into_iter()
            .flatten()
            .all(|area| self.access.role_in(area).is_some())
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use sea_orm::DatabaseConnection;
    use serde_json::json;

    use super::*;
    use crate::{
        areas::{AreaPolicy, Consequence, Evidence},
        roles::{Role, REVOKED_ROLE},
        shared::errors::AppResult,
    };

    struct Docker;

    #[async_trait]
    impl AreaPolicy for Docker {
        fn area(&self) -> Area {
            Area::Servers
        }
        async fn evidence(&self, _db: &DatabaseConnection) -> AppResult<Evidence> {
            unreachable!()
        }
        async fn consequences(&self, _db: &DatabaseConnection) -> AppResult<Vec<Consequence>> {
            unreachable!()
        }
        fn event_prefixes(&self) -> &'static [&'static str] {
            &["docker:"]
        }
    }

    fn evento(tipo: &str, payload: serde_json::Value) -> DomainEvent {
        DomainEvent {
            event_type: tipo.into(),
            payload,
            occurred_at: String::new(),
        }
    }

    fn plateia(areas: &[(Area, Role)]) -> EventAudience {
        EventAudience::new(
            Some(7),
            AreaAccess::new(Role::Operator, areas.iter().copied().collect()),
            AreaPolicies::new(vec![Box::new(Docker)]),
        )
    }

    #[test]
    fn evento_de_area_so_chega_a_quem_tem_acesso() {
        let docker = evento("docker:snapshot", json!({}));
        assert!(!plateia(&[]).admits(&docker));
        assert!(plateia(&[(Area::Servers, Role::Viewer)]).admits(&docker));
        assert!(
            plateia(&[]).admits(&evento("monitor:result", json!({}))),
            "núcleo chega"
        );
    }

    #[test]
    fn evento_do_nucleo_sobre_outra_area_pede_acesso_a_ela() {
        let tarefa = evento("scheduled_task:updated", json!({ "area": "servers" }));
        assert!(!plateia(&[]).admits(&tarefa));
        assert!(plateia(&[(Area::Servers, Role::Viewer)]).admits(&tarefa));
        assert!(plateia(&[]).admits(&evento("scheduled_task:updated", json!({ "area": "core" }))));
    }

    #[test]
    fn pedido_de_aprovacao_da_ia_so_chega_ao_dono() {
        for tipo in ["ai:approval_pending", "ai:approval_resolved"] {
            assert!(plateia(&[]).admits(&evento(tipo, json!({ "userId": 7 }))));
            assert!(!plateia(&[]).admits(&evento(tipo, json!({ "userId": 8 }))));
            assert!(!plateia(&[]).admits(&evento(tipo, json!({}))), "sem dono");
            let mut anonima = EventAudience::new(
                None,
                AreaAccess::new(Role::Viewer, [].into()),
                AreaPolicies::new(vec![]),
            );
            assert!(!anonima.admits(&evento(tipo, json!({}))));
        }
    }

    #[test]
    fn evento_de_usuario_so_chega_a_ele_e_atualiza_o_acesso() {
        let mut minha = plateia(&[]);
        let outro = evento(
            ACCESS_UPDATED_EVENT,
            json!({ "userId": 8, "role": "viewer" }),
        );
        assert!(!minha.admits(&outro));
        let meu = evento(
            ACCESS_UPDATED_EVENT,
            json!({ "userId": 7, "role": "operator", "areaRoles": { "servers": "viewer" } }),
        );
        assert!(minha.admits(&meu));
        assert!(
            minha.admits(&evento("docker:snapshot", json!({}))),
            "o acesso novo vale na mesma conexão"
        );
        assert!(!minha.is_revoked(), "mudar de papel não encerra a sessão");
    }

    #[test]
    fn sessao_encerrada_nao_volta_a_receber_nada() {
        let mut minha = plateia(&[(Area::Servers, Role::Viewer)]);
        let acesso = |role: &str| {
            evento(
                ACCESS_UPDATED_EVENT,
                json!({ "userId": 7, "role": role, "areaRoles": {} }),
            )
        };
        assert!(minha.admits(&acesso(REVOKED_ROLE)), "o aviso chega à tela");
        assert!(minha.is_revoked());

        // O cadastro editado depois, a releitura do banco e o que é pessoal:
        // nada devolve a conexão antiga.
        assert!(!minha.admits(&acesso("admin")));
        minha.set_access(AreaAccess::new(Role::Admin, [].into()));
        assert!(minha.is_revoked());
        for tipo in ["monitor:result", "docker:snapshot"] {
            assert!(!minha.admits(&evento(tipo, json!({}))));
        }
        for tipo in ["user:menu_updated", "ai:approval_pending"] {
            assert!(!minha.admits(&evento(tipo, json!({ "userId": 7 }))));
        }
    }

    #[test]
    fn trocar_a_propria_senha_fecha_sem_avisar_a_sessao_que_trocou() {
        let end = evento(
            ACCESS_UPDATED_EVENT,
            json!({ "userId": 7, "role": REVOKED_ROLE, "areaRoles": {}, "keptSession": "a" }),
        );
        let mut mine = plateia(&[]).of_session(Some("a"));
        assert!(!mine.admits(&end), "a tela que trocou não recebe o aviso");
        assert!(mine.is_revoked(), "mas a conexão fecha");
        mine.set_access(AreaAccess::new(Role::Admin, [].into()));
        assert!(!mine.admits(&evento("monitor:result", json!({}))));
        for other in [Some("b"), None] {
            let mut other = plateia(&[]).of_session(other);
            assert!(other.admits(&end));
            assert!(other.is_revoked());
        }
    }
}
