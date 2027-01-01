//! O catálogo completo de ferramentas da IA, como o ponto de montagem o
//! monta: os testes que precisam de todas as ferramentas de todas as áreas
//! (nomes, grupos, política, o contrato do chat e o custo fixo por rodada).
//! Vivem aqui, e não no crate do assistente, porque só o ponto de montagem
//! conhece todas as áreas.

use std::{collections::HashSet, path::PathBuf};

use netmonitor_assistant::{
    harness::{compaction::estimate_tokens, contract::chat_contract, prompt::build_system_prompt},
    settings::AiSettings,
};
use netmonitor_core::{
    ai::{
        automation::AiAutomationMode,
        risk::{AiToolRisk, Approval},
        tools::{
            McpExposure, ToolGroup, ToolGroups, ToolKind, ToolPolicy, ToolRegistry,
            UnattendedTools, LOAD_TOOLS,
        },
    },
    areas::{Area, AreaSet},
};

use super::{ai_tool_catalog, install_ai_tools, install_dashboard_widgets};

#[test]
fn nomes_sao_unicos() {
    install_dashboard_widgets();
    install_ai_tools();
    let handlers = ai_tool_catalog();
    let names: HashSet<&str> = handlers.iter().map(|handler| handler.name()).collect();
    assert_eq!(names.len(), handlers.len());
}

/// O MCP dá o escopo pela exposição que a ferramenta declara (ADR 024). Uma
/// ferramenta de deploy que esquecesse de declarar cairia no escopo `read`,
/// que até um viewer concede — em vez de `deploys:read`/`deploys:write`.
#[test]
fn ferramenta_de_deploy_declara_a_exposicao_mcp() {
    install_dashboard_widgets();
    install_ai_tools();
    let deploy_tools: Vec<_> = ai_tool_catalog()
        .into_iter()
        .filter(|handler| handler.area() == Area::Servers)
        .filter(|handler| {
            handler.name().contains("deploy")
                || handler.name().contains("build")
                || handler.name().contains("ci_runner")
        })
        .collect();
    assert!(!deploy_tools.is_empty());
    for handler in deploy_tools {
        assert_ne!(
            handler.mcp_exposure(),
            McpExposure::ByKind,
            "{} precisa declarar mcp_exposure",
            handler.name()
        );
    }
}

#[test]
fn todo_contrato_e_um_objeto_json_schema() {
    install_dashboard_widgets();
    install_ai_tools();
    for handler in ai_tool_catalog() {
        let schema = handler.parameters();
        assert_eq!(schema["type"], "object", "{}", handler.name());
        assert!(schema["properties"].is_object(), "{}", handler.name());
        assert!(!handler.description().is_empty(), "{}", handler.name());
    }
}

#[test]
fn ferramentas_ativas_so_entram_quando_liberadas() {
    install_dashboard_widgets();
    install_ai_tools();
    let passivas = ToolRegistry::new(ToolPolicy::passive());
    let nomes: Vec<String> = passivas
        .definitions()
        .into_iter()
        .map(|tool| tool.function.name)
        .collect();
    assert!(nomes.contains(&"chart_monitor_latency".to_string()));
    assert!(nomes.contains(&"get_device_interfaces".to_string()));
    assert!(
        nomes.contains(&"web_search".to_string()),
        "resumo de incidente também pesquisa na web"
    );
    assert!(!nomes.contains(&"ping_host".to_string()));

    assert!(!nomes.contains(&"silence_alert".to_string()));
    assert!(
        !nomes.contains(&"ask_user".to_string()),
        "rotina automática não tem a quem perguntar"
    );

    let todas = ToolRegistry::new(ToolPolicy {
        allow_active: true,
        actions: AiAutomationMode::Confirm,
        confirm_active: false,
        interactive: true,
        container_actions: AiAutomationMode::Confirm,
        areas: AreaSet::ALL,
        writable: AreaSet::ALL,
        ..ToolPolicy::passive()
    });
    assert_eq!(todas.definitions().len(), ai_tool_catalog().len());
}

#[test]
fn catalogo_sob_demanda_manda_o_nucleo_e_so_o_que_foi_carregado() {
    install_dashboard_widgets();
    install_ai_tools();
    let registro = ToolRegistry::new(ToolPolicy {
        allow_active: true,
        actions: AiAutomationMode::Off,
        confirm_active: false,
        interactive: true,
        container_actions: AiAutomationMode::Confirm,
        areas: AreaSet::ALL,
        writable: AreaSet::ALL,
        ..ToolPolicy::passive()
    });
    let nomes = |carregados: &ToolGroups| -> Vec<String> {
        registro
            .definitions_for(carregados)
            .into_iter()
            .map(|tool| tool.function.name)
            .collect()
    };

    let nucleo = nomes(&ToolGroups::new());
    assert!(nucleo.contains(&"grep".to_string()));
    assert!(nucleo.contains(&"ask_user".to_string()));
    assert!(!nucleo.contains(&"chart_monitor_latency".to_string()));
    assert!(nucleo.contains(&LOAD_TOOLS.to_string()));
    assert!(
        !registro.available_groups().contains(&ToolGroup::Actions),
        "ação desligada não entra nem no catálogo"
    );

    let com_graficos = nomes(&ToolGroups::from([ToolGroup::Charts]));
    assert!(com_graficos.contains(&"chart_monitor_latency".to_string()));
    assert_eq!(
        com_graficos[..nucleo.len()],
        nucleo[..],
        "grupo carregado entra no fim: o prefixo em cache não muda"
    );

    let depois = nomes(&ToolGroups::from([ToolGroup::Charts, ToolGroup::History]));
    assert_eq!(depois[..com_graficos.len()], com_graficos[..]);

    let tudo: ToolGroups = registro.available_groups().into_iter().collect();
    assert!(
        !nomes(&tudo).contains(&LOAD_TOOLS.to_string()),
        "nada a carregar, sem load_tools"
    );
}

#[test]
fn tarefa_agendada_so_roda_o_que_dispensa_alguem_do_outro_lado() {
    install_dashboard_widgets();
    install_ai_tools();
    let catalogo = UnattendedTools::new();
    let nomes = catalogo.names();
    for agendavel in [
        "get_system_summary",
        "ping_host",
        "silence_alert",
        "create_maintenance_window",
        "toggle_alert_rule",
        "docker_container_action",
        "get_audit_log",
        "web_search",
    ] {
        assert!(nomes.contains(&agendavel), "{agendavel}");
    }
    for fora in [
        "ask_user",
        "device_ssh_exec",
        "run_plugin_action",
        "chart_monitor_latency",
        "get_alert_rules_guide",
        "search_system_docs",
        "create_scheduled_task",
        "list_scheduled_tasks",
    ] {
        assert!(!nomes.contains(&fora), "{fora} não pode virar tarefa");
        assert!(catalogo.contract(fora).is_err());
    }
    assert!(
        catalogo
            .contract("docker_container_action")
            .unwrap()
            .admin_only
    );
    assert!(catalogo.contract("get_audit_log").unwrap().admin_only);
    assert!(!catalogo.contract("ping_host").unwrap().admin_only);
}

#[test]
fn grupos_guardam_a_ordem_de_carga_sem_repetir() {
    install_dashboard_widgets();
    install_ai_tools();
    let mut grupos = ToolGroups::from_ids(&["docker", "history", "inventado", "DOCKER"]);
    assert!(!grupos.insert(ToolGroup::History));
    grupos.insert(ToolGroup::Charts);
    assert_eq!(grupos.ids(), vec!["docker", "history", "charts"]);
}

#[test]
fn nucleo_cabe_num_orcamento_pequeno() {
    install_dashboard_widgets();
    install_ai_tools();
    let registro = ToolRegistry::new(ToolPolicy::from_settings(&AiSettings::default()));
    let tamanho: usize = registro
        .definitions_for(&ToolGroups::new())
        .iter()
        .map(|tool| serde_json::to_string(tool).unwrap().len())
        .sum();
    assert!(
        tamanho < 7_500,
        "o núcleo vai em toda rodada: {tamanho} caracteres"
    );
}

#[test]
fn acao_em_container_segue_o_modo_configurado() {
    install_dashboard_widgets();
    install_ai_tools();
    let modo = |container_actions| {
        ToolRegistry::new(ToolPolicy {
            container_actions,
            ..ToolPolicy::from_settings(&AiSettings::default())
        })
    };
    let padrao = ToolRegistry::new(ToolPolicy::from_settings(&AiSettings::default()));
    assert!(
        padrao.needs_confirmation("docker_container_action"),
        "o padrão é pedir permissão"
    );

    let auto = modo(AiAutomationMode::Auto);
    assert!(!auto.needs_confirmation("docker_container_action"));
    assert!(auto
        .tool_names(ToolGroup::Docker)
        .contains(&"docker_container_action"));

    let desligado = modo(AiAutomationMode::Off);
    assert!(!desligado
        .tool_names(ToolGroup::Docker)
        .contains(&"docker_container_action"));

    let rotina = ToolRegistry::new(ToolPolicy::passive());
    assert!(
        !rotina
            .tool_names(ToolGroup::Docker)
            .contains(&"docker_container_action"),
        "rotina automática nunca mexe em container"
    );
}

#[test]
fn acoes_sempre_pedem_confirmacao_e_testes_ativos_so_quando_configurado() {
    install_dashboard_widgets();
    install_ai_tools();
    let sem = ToolPolicy {
        allow_active: true,
        actions: AiAutomationMode::Confirm,
        confirm_active: false,
        interactive: true,
        container_actions: AiAutomationMode::Confirm,
        areas: AreaSet::ALL,
        writable: AreaSet::ALL,
        ..ToolPolicy::passive()
    };
    assert!(!sem.needs_confirmation(ToolKind::Passive));
    assert!(!sem.needs_confirmation(ToolKind::Active));
    assert!(!sem.needs_confirmation(ToolKind::Interactive));
    assert!(sem.needs_confirmation(ToolKind::Action));

    let com = ToolPolicy {
        confirm_active: true,
        ..sem
    };
    assert!(com.needs_confirmation(ToolKind::Active));

    let registro = ToolRegistry::new(com);
    assert!(registro.needs_confirmation("silence_alert"));
    assert!(registro.needs_confirmation("ping_host"));
    assert!(!registro.needs_confirmation("get_alerts"));
    assert!(!registro.needs_confirmation("inexistente"));
}

#[test]
fn automatico_roda_risco_baixo_e_medio_e_pergunta_o_alto() {
    install_dashboard_widgets();
    install_ai_tools();
    let politica = ToolPolicy {
        actions: AiAutomationMode::Auto,
        ..ToolPolicy::from_settings(&AiSettings::default())
    };
    assert!(!politica.needs_confirmation(ToolKind::Action));
    assert_eq!(
        politica.approval(ToolKind::Action, AiToolRisk::Medium),
        Approval::Run
    );
    assert_eq!(
        politica.approval(ToolKind::Action, AiToolRisk::High),
        Approval::Ask
    );

    let pedir = ToolPolicy {
        actions: AiAutomationMode::Confirm,
        ..politica
    };
    assert_eq!(
        pedir.approval(ToolKind::Action, AiToolRisk::Low),
        Approval::Ask,
        "pedir permissão pergunta mesmo o risco baixo"
    );
    assert_eq!(
        politica.approval(ToolKind::Passive, AiToolRisk::Low),
        Approval::Run
    );
}

#[test]
fn acesso_a_equipamento_nunca_e_liberado_pelo_risco() {
    install_dashboard_widgets();
    install_ai_tools();
    let politica = ToolPolicy {
        allow_active: true,
        confirm_active: false,
        actions: AiAutomationMode::Auto,
        interactive: true,
        container_actions: AiAutomationMode::Auto,
        areas: AreaSet::ALL,
        writable: AreaSet::ALL,
        ..ToolPolicy::passive()
    };
    assert!(politica.needs_confirmation(ToolKind::DeviceAccess));
    assert_eq!(
        politica.approval(ToolKind::DeviceAccess, AiToolRisk::Low),
        Approval::Ask,
        "ADR 012: só o aceitar automaticamente da conversa dispensa"
    );
}

#[test]
fn sem_a_area_servidores_nenhuma_ferramenta_docker_nem_grupo_docker() {
    install_dashboard_widgets();
    install_ai_tools();
    let politica = ToolPolicy::from_settings(&AiSettings::default())
        .with_areas(AreaSet::ALL.without(Area::Servers));
    assert_eq!(politica.container_actions, AiAutomationMode::Off);
    let registro = ToolRegistry::new(politica);
    assert!(
        !registro
            .definitions()
            .iter()
            .any(|tool| tool.function.name.contains("docker")),
        "ferramenta docker_* com a área desligada"
    );
    assert!(!registro.available_groups().contains(&ToolGroup::Docker));
    let catalogo = UnattendedTools::for_areas(AreaSet::ALL.without(Area::Servers));
    assert!(!catalogo.names().iter().any(|name| name.contains("docker")));
    // E com tudo ligado elas voltam.
    assert!(UnattendedTools::new()
        .names()
        .iter()
        .any(|name| name.contains("docker")));
}

/// Reescreve `backend/contracts/ai_chat.json` quando o contrato muda.
#[tokio::test]
async fn exporta_o_contrato_do_chat() {
    let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    install_dashboard_widgets();
    install_ai_tools();
    let contract = chat_contract(&db).await;
    assert!(!contract.core.is_empty());
    assert!(contract.load_tools.is_some());
    assert!(contract.groups.iter().all(|group| !group.tools.is_empty()));
    assert!(contract.system_prompt_on_demand.contains("{{today}}"));
    assert!(contract.turn_context.contains("{{now}}"));

    let json = serde_json::to_string_pretty(&contract).unwrap() + "\n";
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("contracts/ai_chat.json");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(json.as_str()) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, json).unwrap();
    }
}

/// O que toda pergunta de verdade paga em cada rodada, antes de qualquer
/// dado: o system prompt e o núcleo de ferramentas. Medido em 3.139
/// tokens (era 3.055, 3.044, 3.028, 3.021, 3.038, depois 2.795, 2.589, 2.675, 2.727 e 2.970). Subir o teto é
/// decisão, não acidente: cada token a mais aqui se paga em toda rodada de
/// toda pergunta. Última subida (3.060 → 3.150): grupo `firewall` no
/// `load_tools` e suas 7 ferramentas (`get_firewall_overview`,
/// `get_firewall_rules`, `get_firewall_traffic_summary`, `get_firewall_threats`,
/// `get_firewall_hourly_pattern`, `plan_firewall_change`,
/// `apply_firewall_quick_block` — firewall multi-servidor, ADR 036), ~84 tokens.
/// Antes (3.045 → 3.060): `get_ci_runners` e
/// `ci_runner_action` na linha do grupo `docker` (diagnóstico e configuração
/// de runners do GitHub pela IA/MCP, ADR 029 — decisão do produto em
/// 2026-12-18), ~11 tokens. Antes (3.035 → 3.045): `get_docker_transfers` e
/// `docker_transfer_action` na linha do grupo `docker` (consultar e decidir
/// sobre migrações entre servidores, ADR 026 — decisão do produto em
/// 2026-11-30), ~16 tokens. Antes (3.025 → 3.035): `get_deploy_readiness` na
/// linha do grupo `docker` (prontidão do deploy contínuo para IA/MCP, ADR 024),
/// ~7 tokens. Antes (3.000 → 3.025): `chart_logs_volume` e
/// `chart_docker_usage` na linha do grupo `charts` e a regra 5 (gráfico só
/// por `chart_*`), ~21 tokens — sem ela o modelo pequeno inventava gráfico
/// ("o gráfico mostra…", `<analysis_chart>`) para dado sem ferramenta.
/// Antes (2.995 → 3.000): "Wi-Fi" na linha do grupo
/// `platform` (a seção `wifi` do `get_platform_status`), ~2 tokens; a regra
/// da tela aberta foi para o `<contexto>`, que só a carrega quando há tela.
/// Antes (2.985 → 2.995): `get_deploy_guide` na
/// linha do grupo `docker` (o guia do primeiro deploy, que a IA conduz),
/// ~5 tokens. Antes (2.975 → 2.985): `get_builds` e
/// `get_build_log` na linha do grupo `docker` (compilação no servidor,
/// ADR 023), ~9 tokens. Antes (2.775 → 2.975): a ferramenta `web_search`
/// no núcleo (`ToolGroup::Core`), ~195 tokens. Antes (2.750 → 2.775): o
/// grupo `dashboard` (layout do dashboard) no catálogo e no `enum` do
/// `load_tools`, ~10 tokens. Antes (2.700 → 2.750): o grupo `schedules`
/// (tarefas agendadas) no catálogo, ~50 tokens — a linha com os cinco
/// nomes é o que deixa a IA agendar sem um `load_tools` às cegas. Antes
/// (2.650 → 2.700): o grupo `audit` e a `list_plugin_apps`, ~25 tokens.
#[test]
fn custo_fixo_por_rodada_cabe_no_orcamento() {
    const BUDGET: u64 = 3_150;
    install_dashboard_widgets();
    install_ai_tools();
    let settings = AiSettings {
        action_mode: AiAutomationMode::Auto,
        container_actions: AiAutomationMode::Auto,
        ..AiSettings::default()
    };
    let policy = ToolPolicy::from_settings(&settings);
    let prompt = build_system_prompt(&settings, policy, true);
    let core = ToolRegistry::new(policy).definitions_for(&ToolGroups::new());
    let fixed = estimate_tokens(&prompt) + estimate_tokens(&serde_json::to_string(&core).unwrap());
    assert!(
        fixed <= BUDGET,
        "prompt + núcleo = ~{fixed} tokens, acima do orçamento de {BUDGET}"
    );
}

/// A consulta que uma tela faz antes da primeira rodada existe, é só de
/// leitura, recebe argumentos válidos e está num grupo que a tela carrega (ou
/// no núcleo, sempre presente).
#[test]
fn consulta_de_cada_tela_e_uma_ferramenta_de_leitura_da_propria_tela() {
    install_dashboard_widgets();
    install_ai_tools();
    let handlers = ai_tool_catalog();
    for screen in &netmonitor_assistant::screens::SCREENS {
        let Some((name, arguments)) = screen.prefetch else {
            continue;
        };
        let handler = handlers
            .iter()
            .find(|handler| handler.name() == name)
            .unwrap_or_else(|| panic!("tela {}: ferramenta {name} não existe", screen.id));
        assert_eq!(handler.kind(), ToolKind::Passive, "tela {}", screen.id);
        assert!(
            serde_json::from_str::<serde_json::Value>(arguments).is_ok_and(|v| v.is_object()),
            "tela {}: argumentos {arguments}",
            screen.id
        );
        let group = handler.group();
        assert!(
            group == ToolGroup::Core || screen.groups.contains(&group),
            "tela {}: {name} é do grupo {group:?}, que a tela não carrega",
            screen.id
        );
    }
}
