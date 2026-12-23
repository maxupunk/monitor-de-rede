//! Quem pode agendar, rodar e ler uma tarefa: vale o papel na área da
//! ferramenta (ADR 019), a mesma regra do chat ([`ToolPolicy::with_access`]).
//!
//! A execução agendada não passa pelo guard da API nem pela política do chat.
//! Sem esta conferência, a tarefa leria uma área que o dono dela não enxerga.

use netmonitor_core::{
    ai::tools::{area_of_tool, ToolContract, ToolPolicy, UnattendedTools},
    areas::Area,
    models::scheduled_tasks,
    roles::{AreaAccess, Role},
};

/// Quem está lendo ou parando uma tarefa.
///
/// Quem assina a tarefa e perdeu o acesso à área dela não a perde de vista:
/// vê que ela existe e por que falha, e pode pausá-la ou excluí-la. O dado da
/// área (argumentos, mensagem, histórico) e a execução continuam fechados.
#[derive(Debug, Clone)]
pub struct Reader {
    pub user_id: Option<i64>,
    pub access: AreaAccess,
}

impl Reader {
    #[must_use]
    pub fn owns(&self, task: &scheduled_tasks::Model) -> bool {
        self.user_id.is_some() && task.user_id == self.user_id
    }

    /// Vê os dados da tarefa: argumentos, mensagem e histórico.
    #[must_use]
    pub fn can_read(&self, task: &scheduled_tasks::Model) -> bool {
        unreadable_area(&self.access, &task.tool).is_none()
    }

    /// Vê a tarefa na lista, ainda que sem os dados dela.
    #[must_use]
    pub fn can_list(&self, task: &scheduled_tasks::Model) -> bool {
        self.owns(task) || self.can_read(task)
    }

    /// Por que não pode pausar nem excluir; `None` quando pode.
    #[must_use]
    pub fn stop_refusal(&self, task: &scheduled_tasks::Model) -> Option<Refusal> {
        if self.owns(task) {
            return None;
        }
        refusal_of_tool(&self.access, &task.tool)
    }

    /// Por que não pode rodar, retomar nem editar, com o que fazer; `None`
    /// quando pode.
    #[must_use]
    pub fn run_refusal(&self, task: &scheduled_tasks::Model) -> Option<String> {
        let reason = refusal_of_tool(&self.access, &task.tool)?.for_author();
        Some(if self.owns(task) {
            format!("{reason} Enquanto isso ela falha a cada horário: pause ou exclua a tarefa.")
        } else {
            reason
        })
    }
}

/// Por que a ferramenta está fora do alcance de alguém.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Sem papel na área da ferramenta.
    NoAccess(Area),
    /// A ação é exclusiva do administrador.
    AdminOnly,
    /// A ferramenta muda algo, e o papel na área é só de leitura.
    ReadOnly(Area),
}

impl Refusal {
    /// A recusa para quem está pedindo.
    #[must_use]
    pub fn for_author(self) -> String {
        match self {
            Self::NoAccess(area) => format!(
                "Você não tem acesso à área {}. Peça a um administrador.",
                area.title()
            ),
            Self::AdminOnly => "Só o administrador pode agendar ou rodar esta ação.".to_string(),
            Self::ReadOnly(area) => format!(
                "Seu papel na área {} é só de leitura, e esta ação muda algo nela. Peça a um administrador.",
                area.title()
            ),
        }
    }

    /// A recusa no histórico, quando quem assina a tarefa perdeu o acesso.
    #[must_use]
    pub fn for_owner(self, name: &str) -> String {
        let reason = match self {
            Self::NoAccess(area) => format!("{name} não tem acesso à área {}", area.title()),
            Self::AdminOnly => {
                format!("Só o administrador roda esta ação, e {name} não é administrador")
            }
            Self::ReadOnly(area) => {
                format!("{name} só tem leitura na área {}", area.title())
            }
        };
        format!(
            "{reason}: devolva o acesso, ou peça a quem tem que edite e salve a tarefa para assumi-la"
        )
    }
}

/// Por que este acesso não alcança a ferramenta; `None` quando alcança.
#[must_use]
pub fn refusal(access: &AreaAccess, contract: &ToolContract) -> Option<Refusal> {
    let Some(role) = access.role_in(contract.area) else {
        return Some(Refusal::NoAccess(contract.area));
    };
    if contract.admin_only && role != Role::Admin {
        return Some(Refusal::AdminOnly);
    }
    (!ToolPolicy::unattended()
        .with_access(access)
        .admits(contract.kind, contract.area))
    .then_some(Refusal::ReadOnly(contract.area))
}

/// Como [`refusal`], pelo nome gravado na tarefa. Da ferramenta que saiu do
/// catálogo só resta conferir a área, se ainda for conhecida.
#[must_use]
pub fn refusal_of_tool(access: &AreaAccess, tool: &str) -> Option<Refusal> {
    match UnattendedTools::new().contract(tool) {
        Ok(contract) => refusal(access, &contract),
        Err(_) => unreadable_area(access, tool).map(Refusal::NoAccess),
    }
}

/// A área que impede este acesso de ver a tarefa e o resultado dela; `None`
/// quando pode ver.
#[must_use]
pub fn unreadable_area(access: &AreaAccess, tool: &str) -> Option<Area> {
    let area = area_of_tool(tool).unwrap_or(Area::Core);
    access.role_in(area).is_none().then_some(area)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use netmonitor_core::ai::tools::{ToolGroup, ToolKind};
    use serde_json::json;

    use super::*;

    fn contrato(kind: ToolKind, area: Area) -> ToolContract {
        ToolContract {
            name: "ferramenta",
            description: "",
            group: ToolGroup::Schedules,
            kind,
            admin_only: kind == ToolKind::ContainerAction,
            area,
            parameters: json!({}),
        }
    }

    fn operador(areas: &[(Area, Role)]) -> AreaAccess {
        AreaAccess::new(Role::Operator, areas.iter().copied().collect())
    }

    #[test]
    fn vale_o_papel_na_area_da_ferramenta() {
        let consulta = contrato(ToolKind::Passive, Area::Servers);
        let acao = contrato(ToolKind::Action, Area::Servers);
        let container = contrato(ToolKind::ContainerAction, Area::Servers);

        let sem_papel = operador(&[]);
        assert_eq!(
            refusal(&sem_papel, &consulta),
            Some(Refusal::NoAccess(Area::Servers))
        );
        assert_eq!(
            refusal(&sem_papel, &contrato(ToolKind::Action, Area::Core)),
            None,
            "no Núcleo vale o papel global"
        );

        let leitor = operador(&[(Area::Servers, Role::Viewer)]);
        assert_eq!(refusal(&leitor, &consulta), None);
        assert_eq!(
            refusal(&leitor, &acao),
            Some(Refusal::ReadOnly(Area::Servers))
        );

        let da_area = operador(&[(Area::Servers, Role::Operator)]);
        assert_eq!(refusal(&da_area, &acao), None);
        assert_eq!(refusal(&da_area, &container), Some(Refusal::AdminOnly));

        let admin = AreaAccess::new(Role::Admin, BTreeMap::new());
        assert_eq!(refusal(&admin, &container), None);
    }

    #[test]
    fn a_mensagem_diz_a_area_e_o_que_fazer() {
        let dono = Refusal::NoAccess(Area::Vpn).for_owner("Ana");
        assert!(dono.contains("Ana") && dono.contains(Area::Vpn.title()));
        assert!(dono.contains("edite e salve"), "{dono}");
        let autor = Refusal::ReadOnly(Area::Servers).for_author();
        assert!(autor.contains(Area::Servers.title()) && autor.contains("administrador"));
    }
}
