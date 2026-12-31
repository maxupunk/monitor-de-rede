# Firewall Multi-Servidor — Especificação de UX e Frontend (Flutter M3)

> **Escopo:** especificação completa de experiência do usuário, navegação, mapa animado de tráfego, editores Básico e Avançado, fluxo seguro anti-lockout, alertas de 1 clique, acessibilidade, performance e arquitetura de widgets (SOLID/DRY) no frontend Flutter (Web PWA e Android).
>
> **Alinhamento de contratos:** [ADR 036](../adr/036-firewall-multi-servidor.md) (`@arquiteto`), [drivers.md](drivers.md) (`@drivers`), [monitoramento_trafego.md](monitoramento_trafego.md) (`@trafego`) e [deteccao_ameacas.md](deteccao_ameacas.md) (`@deteccao`).

---

## 1. Princípios de Design e Aderência ao NetMonitor

O módulo de Firewall segue integralmente o design system e as guardas arquiteturais do repositório (`AGENTS.md` §2, §7, §9, §10–§14):

1. **Clareza progressiva sem sacrificar poder**: um operador leigo consegue liberar uma porta, bloquear um atacante ou entender o tráfego em menos de 30 segundos no **Modo Básico**; um administrador experiente acessa prioridades numéricas, NAT completo, objetos v4/v6 e o ruleset nativo (`nftables` / `uci` / `routeros_script`) no **Modo Avançado** — ambos editando o **mesmo modelo canônico** (`CanonicalRuleset`).
2. **Prevenção ativa de lockout**: nenhuma alteração estrutural entra em vigor sem prévia + validação no alvo (`dry_run`), garantia explícita de preservação do acesso de gerência (`managementGuard`) e **confirmação com reversão automática (`commit-confirm`)**.
3. **Zero `if (driver == ...)` na UI**: campos, assistentes e avisos são guiados exclusivamente por `DriverCapabilities` e `DriverDiagnosticCode` recebidos do backend (OCP/DIP).
4. **Tempo real 100% por SSE — polling proibido (`AGENTS.md` §9)**:
   - Todas as atualizações fluem por `GET /api/events/stream` (`frontend/lib/core/realtime/sse_service.dart`).
   - O coletor de tráfego ao vivo só liga enquanto houver tela montada com `acquireInterest('firewall_traffic')` (liberado no `dispose()`).
   - Quedas de conexão usam `listenStreamReconnect` / `onSseReconnected` (`frontend/lib/core/realtime/stream_resync.dart`) para reidratar uma única vez na reconexão.
   - **Proibido `Timer.periodic(` em toda a árvore `lib/`** (validado por `frontend/test/conventions/solid_dry_conventions_test.dart`): inclusive a contagem regressiva do `commit-confirm` usa `Ticker` / `AnimationController` sincronizado ao `confirmDeadline` do servidor.
5. **Alto contraste e semântica rigorosa (`AGENTS.md` §12)**:
   - Proibido branco/cinza desbotado (`color="default"` ou texto de baixo contraste).
   - Superfícies seguem o padrão único: `SectionCard` (card de página), `NestedPanel` (painel interno), `ChoiceCard` (card clicável), raio `AppTheme.borderRadius` (`12.0`).
   - Cores exclusivas de `AppSemanticColors` (`frontend/lib/theme/app_theme.dart`): `success`, `info`, `warning`, `caution`, `error`, `primary`, `secondary`.
   - **Nunca usar `SemanticTone.plugin`** (reservado exclusivamente a plugins de dispositivo) nem `SemanticTone.ai` fora de componentes do Assistente IA.
6. **Qualidade Flutter & Convenções Automáticas (`AGENTS.md` §2, §11, §14)**:
   - Checar `mounted` / `context.mounted` após todo `await`; nunca chamar `ref.read(...)` dentro de `dispose()` (capturar referências em `initState()`).
   - Todo dropdown usa exclusivamente `AppDropdownFormField<T>` com `key: ValueKey(valorResolvido)` quando o valor puder mudar por carregamento assíncrono.
   - Toda barra de abas usa `AppTabBar` / `AppTabBar.pinned`.
   - Zero `apiClientProvider` em `pages/` e `widgets/`; toda chamada HTTP passa pelos `Notifier`s em `features/firewall/providers/`.
   - Zero `.toStringAsFixed(` fora de `frontend/lib/core/utils/formatters.dart`; zero `err.toString()` / `error.toString()` (usar `describeError(err)`).

---

## 2. Arquitetura de Informação, Área e Navegação

### 2.1 Área do Produto e Controle de Acesso (ADR 017 / ADR 019)

Conforme definido no ADR 036:

- **Área:** `ProductArea.core` (sem criar 5ª área). Assim o Firewall fica disponível tanto em instalações "só Servidores" (Debian) quanto "só Rede" (OpenWrt e MikroTik), seguindo o mesmo critério de `/devices`, `/remote-servers`, `/alerts` e `/logs`.
- **Registro declarativo:** todas as rotas, entradas de menu, eventos SSE, widget de Dashboard, aba de Dispositivo, ações de Alerta, cartão de Configurações (Listas de Reputação) e telas da IA são registrados em `frontend/lib/areas/core_area.dart` via `AreaContribution`.
- **Isolamento de pasta:** os arquivos vivem em `frontend/lib/features/firewall/` (`models/`, `providers/`, `pages/`, `widgets/`, `canvas/`, `utils/`), adicionando regra equivalente em `frontend/test/conventions/solid_dry_conventions_test.dart` (`_forbiddenFeatureTargetsFor`) para proibir imports cruzados com `network`, `servers`, `plugins`, `vpn` e `ai`.
- **Papéis na UI (`Role::can_manage_firewall`) e distinção contra permissão do agente (`agentPermission`):**

| Papel (`UserRole`) | Visualizar frota, tráfego e regras | Simular alterações em memória e rodar prévia / `dry_run` | Reconhecer / silenciar alertas | Salvar rascunho, aplicar, `rollback`, `quick_block` |
| :--- | :---: | :---: | :---: | :---: |
| **`admin`** | Sim | Sim | Sim | **Sim** (se `agentPermission == "write"` no alvo Linux) |
| **`operator`** | Sim | Sim (*modo simulação local*) | Sim | Não (exibe selo *"Somente admin aplica"*) |
| **`viewer`** | Sim | Não | Não | Não (exibe selo *"Somente leitura"*) |

> **Como funciona a prévia/`dry_run` para `operator`:** em `/firewall/rules`, o `operator` pode alternar para um *modo simulação em memória* (sem persistir rascunho nem enviar `apply`), montar mudanças propostas e clicar em **"Simular prévia e dry-run"** para inspecionar o diff nativo e avisos do driver antes de pedir aprovação a um `admin`. Os botões **"Salvar rascunho"**, **"Aplicar"** e **"Bloquear IP"** permanecem desabilitados com tooltip *"Requer perfil Administrador"*. Para alvos Debian, a UI lê `FirewallTargetSummary.agentPermission` (`"none" | "read" | "write"`) e `canApply` para distinguir claramente *"permissão do usuário insuficiente"* de *"agente liberou apenas `firewall_read`"*.

### 2.2 Entrada no Menu Lateral e Pontos de Acesso Contextuais

1. **Menu lateral (`core_area.dart`)**:
   - Seção: `NavSectionId.monitoring` (`order: 35`, logo após `Dispositivos` em `30`), `area: ProductArea.core`, título `'Firewall'`, ícone `Icons.shield_outlined`, rota `'/firewall'`.
   - *Por que `NavSectionId.monitoring` e não `NavSectionId.network`?* Quando um usuário instala o NetMonitor no perfil "só Servidores" (`ProductArea.network` desligada), colocar um item `core` em `NavSectionId.network` criaria uma seção "Rede" contendo apenas "Firewall". Em `monitoring`, ele convive naturalmente com Dashboard, Dispositivos e Alertas em qualquer combinação de áreas.
2. **Aba na ficha do equipamento (`DeviceDetailTabContribution`)**:
   - Registrada em `core_area.dart` (`id: 'firewall'`, `title: 'Firewall'`, `icon: Icons.shield_outlined`, `area: ProductArea.core`).
   - Exibida **somente** quando o equipamento/agente tiver alvo de firewall cadastrado ou elegível (evitando abas vazias — ADR 017), com resumo rápido + botão `"Abrir no Firewall"` (`/firewall?target=<id>`).
3. **Widget do Dashboard (`DashboardWidgetContribution`)**:
   - Tipo `'firewall_summary'`: exibe saúde dos alvos, contagem de bloqueios ativos, ameaças abertas e alvos em `drift`, com clique direto para `/firewall`.
4. **Ações na Central de Alertas (`AlertActionContribution`)**:
   - Aplicadas quando `target.data?['eventType'] == 'firewall_threat'`: `"Bloquear IP"` (1 clique), `"Ver no mapa de tráfego"`, `"Revisar drift"` e `"Aprovar serviço"`.
5. **Assistente IA (`AiScreenContribution`)**:
   - `id: 'firewall'`, enviando `targetId`, `targetName`, `driverKind`, `status`, `openThreatsCount`, `draftChangesCount` e `activeBlocksCount` no `contextBuilder`.
6. **Integração não-acoplada com VPN (`vpn_firewall_hints_dialog.dart`)**:
   - `frontend/lib/features/vpn/widgets/vpn_firewall_hints_dialog.dart` recebe um parâmetro opcional `VoidCallback? onOpenFirewallWizard` (ou callback via slot do `Core`, sem `features/vpn` importar `features/firewall`). Quando o equipamento VPN for um alvo gerenciado, o diálogo promove o botão primário **"Abrir assistente no Firewall"** (`/firewall/rules?target=<id>&wizard=allow-vpn-icmp`), mantendo o `CodeViewer` copiável como fallback.

### 2.3 Mapa de Rotas e Layout Compartilhado (`FirewallLayoutScaffold`)

Espelhando o padrão multi-host já consolidado de `DockerLayoutScaffold` (`frontend/lib/features/servers/pages/docker_layout_page.dart`), todas as sub-rotas compartilham um cabeçalho compacto com seletor de alvo (`?target=<id>`) e `AppTabBar.pinned`:

| Rota | Aba (`FirewallTab`) | Ícone | Escopo de alvo | Propósito principal | Interesse SSE |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `/firewall` | **Visão geral** | `Icons.dashboard_outlined` | Todos ou específico | Saúde da frota multi-servidor, políticas, drift, alertas, adicionar/importar alvo | `firewall` (via rotas `core`) |
| `/firewall/traffic` | **Tráfego ao vivo** | `Icons.hub_outlined` | Alvo específico | Mapa/Sankey animado de fluxos + tabela acessível + histórico temporal | `firewall_traffic` |
| `/firewall/rules` | **Regras** | `Icons.rule_outlined` | Alvo específico | Editor Básico (assistentes/presets) e Avançado (tabela, NAT, ruleset nativo) | — |
| `/firewall/objects` | **Zonas e objetos** | `Icons.category_outlined` | Alvo específico | Zonas, forwardings, grupos de IP/país/serviço e bloqueios rápidos ativos | — |
| `/firewall/alerts` | **Ameaças** | `Icons.gpp_maybe_outlined` | Todos ou específico | Alertas `firewall_threat`, ações 1 clique, serviços conhecidos, supressões e feeds de reputação | — |
| `/firewall/history` | **Revisões** | `Icons.history` | Alvo específico | Histórico de `firewall_revisions`, diff entre versões e restauração segura | — |

- **Regra de transição de `"Todos os alvos"` → aba de alvo único:** o seletor do cabeçalho oferece `"Todos os alvos"` nas abas **Visão geral** e **Ameaças**. Ao clicar em uma aba de alvo específico (**Tráfego ao vivo**, **Regras**, **Zonas e objetos** ou **Revisões**) enquanto `"Todos os alvos"` está selecionado (ou sem `?target=` na URL), o `FirewallLayoutScaffold` resolve automaticamente o **último alvo visitado na sessão** ou, na ausência deste, o **primeiro alvo `online`** (priorizando alvos com `pendingTx` ou `drift`), atualizando a URL para `?target=<id>` com um selo discreto no seletor; se não houver nenhum alvo cadastrado, exibe `EmptyStateView` com CTA `"Adicionar alvo"`.

```mermaid
flowchart LR
  Nav["Menu Lateral - Monitoramento / Firewall"] --> OV["/firewall - Visão Geral Multi-Alvo"]
  Dash["Widget Dashboard - firewall_summary"] --> OV
  Dev["/devices/:id - Aba Firewall"] --> TR["/firewall/traffic?target=id - Mapa Animado"]
  Alr["Central /alerts - AlertActionContribution"] --> AL["/firewall/alerts?target=id - Ameaças e 1 Clique"]
  Vpn["VPN Hints Dialog (opcional)"] --> RL["/firewall/rules?target=id - Regras Básico e Avançado"]

  OV --> TR
  OV --> RL
  OV --> OB["/firewall/objects?target=id - Zonas, Objetos e Quick Blocks"]
  OV --> AL
  OV --> HS["/firewall/history?target=id - Revisões e Auditoria"]

  RL --> Preview["Sheet: Prévia, Diff e Dry-Run"]
  Preview --> Confirm["Banner Fixo: Commit-Confirm (60s)"]
  Confirm -->|Confirmar| Synced["Sincronizado"]
  Confirm -->|Reverter ou Timeout| Rollback["Restaurado automaticamente"]
```

---

## 3. Visão Geral Multi-Servidor (`/firewall`)

A tela inicial do módulo oferece uma leitura imediata da postura de segurança de **todos os servidores Linux (`debian_nftables`), roteadores OpenWrt (`openwrt_fw4`) e roteadores MikroTik (`mikrotik_routeros`)** gerenciados.

### 3.1 Estrutura Visual

1. **Barra de KPIs (`ResponsiveGrid`, `xs: 2, sm: 2, md: 4, lg: 4`)** usando `KpiCard`:
   - **Alvos protegidos**: `X / Y online` (`SemanticTone.success`, ou `warning` se houver offline).
   - **Atenção / Drift**: contagem de alvos em `drift`, `pending_confirm`, `no_permission` ou `error` (`SemanticTone.warning` / `error`).
   - **Ameaças abertas**: soma de `openThreatsCount` (`SemanticTone.error` quando `> 0`, `success` quando `0`; clique abre `/firewall/alerts`).
   - **Bloqueios ativos**: soma de `activeBlocksCount` (`SemanticTone.info`; clique abre `/firewall/objects#quick-blocks`).
2. **Faixa de alertas críticos ou `commit-confirm` pendente** (somente quando aplicável):
   - Se algum alvo tiver `pendingTx != null`, exibe banner prioritário no topo com contagem regressiva e botões `"Confirmar"` / `"Reverter"` mesmo antes de entrar na aba de regras.
3. **Barra de busca e filtros (`UnifiedFilterBar`)**:
   - Busca por nome do alvo, IP ou site.
   - Chips rápidos (`FilterChip`): `Todos`, `Sincronizados`, `Em drift`, `Com ameaças`, `Debian (nftables)`, `OpenWrt (fw4)`, `MikroTik (RouterOS)`.
   - Sheet de filtros secundários: Site, Modo de coexistência, Política padrão (`INPUT drop` vs `accept`), Nível de permissão (`Gestão completa` vs `Somente leitura`).
   - Ordenação (`FilterSortOption`): `Prioridade (problemas primeiro)`, `Mais ameaças`, `Nome (A–Z)`, `Última alteração`.
4. **Grade de Alvos (`ResponsiveGrid`, `xs: 1, md: 2, xl: 3`)** — cada alvo em um `SectionCard`:
   - **Cabeçalho**: nome do alvo + ícone de tipo (`Icons.dns_outlined` Linux / `Icons.router_outlined` OpenWrt e MikroTik) + `StatusIndicator` (`synced`, `drift`, `pending_confirm`, `applying`, `offline`, `no_permission`, `unmanaged`, `error`) + `SemanticChip` do driver (`nftables` / `OpenWrt fw4` / `MikroTik RouterOS`).
   - **Corpo**:
     - Política padrão resumida em chips de alto contraste: `Entrada: Bloquear` (`success` — postura segura), `Saída: Permitir` (`info`), `Encaminhar: Bloquear` (`success`), destacando em `warning` se `INPUT == accept` num alvo com zona `WAN`.
     - Contadores em linha (`tabularFigures`): regras ativas, bloqueios rápidos (`activeBlocksCount`), ameaças abertas (`openThreatsCount`) e última revisão (`v14 · há 2 h`).
     - Aviso contextual (`NestedPanel`) quando `status == drift`, `unmanagedWarning != null` (ex.: `ufw`/`firewalld` detectado — com seletor de modo `ObserveOnly`/`CoexistIsolatedTable`/`TakeoverAfterImport` quando `capabilities.supportsCoexistenceModes == true` — ou regras manuais do Winbox preservadas), **`managementGuardEnabled == false`** (banner crítico `SemanticTone.error`: *"Proteção Anti-Lockout desativada neste alvo"*), agente apenas com `firewall_read` (`agentPermission == "read"`, modo monitoramento) ou `no_permission` (com botão para ver linha `AGENT_ALLOW`).
   - **Rodapé (`AdaptiveActionsBar.symmetrical`)**:
     - Primárias: **`Tráfego`** (`/firewall/traffic?target=<id>`) e **`Regras`** (`/firewall/rules?target=<id>`).
     - Secundárias / overflow: `Zonas e objetos`, `Ameaças`, `Inspecionar agora` (verifica drift sob demanda), `Importar estado` (se `unmanaged`).
5. **Ação global no topo**: botão `FilledButton.icon` **"Adicionar alvo"** (apenas `admin`), abrindo assistente em `showAdaptiveFormSheet` com três `ChoiceCard`s:
   - *Servidor Debian/Linux (via Agente NetMonitor)* — lista agentes conectados, indica se `firewall` ou `firewall_read` está em `AGENT_ALLOW` (mostrando `AgentAllowLine` se faltar) e executa `ProbeEnvironment` + importação opcional.
   - *Roteador OpenWrt (via SSH dedicado — ADR 016)* — lista dispositivos OpenWrt com acesso dedicado Dropbear configurado (ou orienta a configurar a chave SSH) e valida `fw4`.
   - *Roteador MikroTik (RouterOS via SSH dedicado — ADR 016)* — lista dispositivos MikroTik com chave `ed25519` dedicada (RouterOS ≥ 7.12, usuário `netmonitor`) ou sinaliza suporte sob demanda via credencial de sessão (`DeviceAccessDialog`) em RouterOS 6.x; detecta FastTrack, `/interface/list` e regras existentes sem apagar o que veio do Winbox.

### 3.2 Wireframe — Visão Geral (Desktop e Mobile)

```text
DESKTOP (>= 1200px)
+---------------------------------------------------------------------------------------------------+
| Firewall   [Alvo: Todos os alvos (5) v]                                       [+ Adicionar alvo]  |
| [Visão geral*] [Tráfego ao vivo] [Regras] [Zonas e objetos] [Ameaças (4)] [Revisões]              |
+---------------------------------------------------------------------------------------------------+
| [KPI: Alvos 4/5 online] [KPI: 1 em Drift] [KPI: 4 Ameaças abertas] [KPI: 19 Bloqueios ativos]     |
+---------------------------------------------------------------------------------------------------+
| [ Buscar servidor ou roteador...                     ] [Filtros (0)] [Ordenar]                    |
| (Todos) (Em drift: 1) (Com ameaças: 3) (Debian) (OpenWrt) (MikroTik)                              |
+---------------------------------------------------------------------------------------------------+
| +----------------------------------+ +----------------------------------+ +---------------------+ |
| | [Roteador] Borda Matriz          | | [Roteador] Core MikroTik         | | [Servidor] app-01   | |
| | [OpenWrt fw4]           ● Drift  | | [RouterOS]         ● Sincron.    | | [nftables] ● Sincr. | |
| | Entrada: Drop · Encaminhar: Drop | | Entrada: Drop · Encaminhar: Drop | | Entrada: Drop       | |
| | 24 regras · 8 bloq. · 2 ameaças  | | 31 regras · 7 bloq. · 1 ameaça   | | 18 regras · 4 bloq. | |
| | [! Alterado fora do NetMonitor ] | | [i Regras do Winbox preservadas] | | [i Docker preserv.] | |
| | [ Tráfego ] [ Regras ] [Drift]   | | [ Tráfego ] [ Regras ] [Mais v]  | | [ Tráfego ][Regras] | |
| +----------------------------------+ +----------------------------------+ +---------------------+ |
+---------------------------------------------------------------------------------------------------+

MOBILE (< 600px) — empilhamento limpo sem espremer controles
+------------------------------------------+
| Firewall              [+ Adicionar]      |
| [Alvo: Todos os alvos (5)             v] |
| [Visão geral*] [Tráfego] [Regras] >      |  <- AppTabBar rolável com seta
+------------------------------------------+
| [Alvos: 4/5]         [Em Drift: 1]       |
| [Ameaças: 4]         [Bloqueios: 19]     |
+------------------------------------------+
| [ Buscar...              ] [Filtros] [↕] |
| (Todos) (Em drift) (MikroTik) ->         |
+------------------------------------------+
| +--------------------------------------+ |
| | Core MikroTik  [RouterOS] ● Sincron. | |
| | Entrada: Bloquear · 31 regras · v08  | |
| | [i Regras manuais Winbox preservadas]| |
| | [   Tráfego   ] [    Regras    ]     | |
| +--------------------------------------+ |
+------------------------------------------+
```

---

## 4. Mapa / Fluxo Animado de Tráfego (`/firewall/traffic`)

A visualização de tráfego responde instantaneamente às 3 perguntas que o operador tem ao abrir um firewall: **de onde está vindo o tráfego, por onde está passando e o que está sendo barrado**.

### 4.1 Conceito Visual: Fluxo em 4 Camadas (Sankey Animado)

Em vez de um grafo caótico de força bruta (difícil de ler com dezenas de IPs), adotamos um **diagrama de fluxo direcional em 4 colunas fixas**, leitura natural da esquerda para a direita:

1. **Coluna 1 — Origens (`kind: internet` / IPs externos agrupados por país/ASN ou zonas internas que originam tráfego de saída)**.
2. **Coluna 2 — Borda / Firewall (`kind: edge`)**: cartão central do servidor/roteador selecionado com escudo, indicador de saúde do conntrack (`conntrackUsagePct`) e dois portões visuais:
   - **Passagem superior/central**: tráfego `allow` e `nat` cruza a borda.
   - **Barreira inferior (Escudo vermelho)**: fluxos `drop` / `reject` convergem para a barreira na borda, **param ali e pulsam** — deixando inequivocamente claro que **não atingiram** as zonas internas.
3. **Coluna 3 — Zonas (`kind: zone`)**: nós das zonas configuradas (`WAN`, `LAN`, `DMZ`, `VPN`, `Containers`, `Gerência`), ordenados por volume.
4. **Coluna 4 — Destinos / Serviços (`kind: host`)**: top hosts internos/externos com resumo das portas mais acessadas (`192.168.10.20 · :443, :80`, `db-01 · :5432`, etc.).

```mermaid
flowchart LR
  subgraph C1["1. Origens"]
    O1["Internet - BR / AS28573 (14,2 Mbps)"]
    O2["Internet - RU / 185.220.x.x (420 pps - Port Scan)"]
    O3["Rede VPN - 10.8.0.0/24 (2,1 Mbps)"]
  end

  subgraph C2["2. Borda / Firewall"]
    FW["Borda Escritório - OpenWrt fw4 (Conntrack 18%, 1.240 conexões)"]
    SHIELD["Barreira de Bloqueio (428 pkt/s barrados)"]
  end

  subgraph C3["3. Zonas"]
    Z1["DMZ"]
    Z2["LAN"]
  end

  subgraph C4["4. Destinos / Serviços"]
    D1["nginx-proxy 10.0.2.10 - :443 HTTPS (NAT)"]
    D2["nas-01 192.168.1.5 - :445 SMB"]
  end

  O1 -->|"allow / nat · azul/verde"| FW
  O3 -->|"allow · verde"| FW
  O2 -.->|"drop · vermelho tracejado"| SHIELD
  FW -->|"NAT :443 -> 10.0.2.10:8443"| Z1
  FW -->|"allow"| Z2
  Z1 --> D1
  Z2 --> D2

  style SHIELD fill:#4A1215,stroke:#FF5252,color:#FFB4AB
  style O2 fill:#452400,stroke:#FF9100,color:#FFCC80
```

### 4.2 Codificação Visual Multimodal (Alto Contraste e Daltonismo — WCAG 2.1 AA)

Nenhuma informação depende exclusivamente de cor:

| Veredito / Estado | Cor (`AppSemanticColors`) | Estilo da faixa | Comportamento da partícula | Símbolo / Texto |
| :--- | :--- | :--- | :--- | :--- |
| **`allow`** (Aceito) | `SemanticTone.success` | Curva Bézier sólida | Cápsulas suaves atravessam da origem ao destino | Seta `→` + `"Aceito"` |
| **`nat`** (Redirecionado) | `SemanticTone.info` | Curva Bézier sólida com borda dupla | Cápsulas atravessam com marcador de salto na Borda | Ícone `Icons.alt_route` + `"NAT"` + `natTarget` |
| **`drop` / `reject`** (Bloqueado) | `SemanticTone.error` | Curva Bézier **tracejada** | Partículas avançam até a **Barreira da Borda**, param e emitem pulso contido (nunca cruzam) | Ícone `✕` / escudo + `"Bloqueado"` |
| **Ameaça ativa** (`firewall:threat_detected`) | `SemanticTone.caution` / `error` | Halo ao redor do nó de origem | Pulso suave no anel externo do nó | Badge `⚠` com nome da ameaça clicável |
| **Selecionado / Filtrado** | `colorScheme.primary` | Halo duplo + demais fluxos com opacidade `0.22` | Velocidade destacada; demais atenuados | Foco com borda 2px |

- **Espessura da faixa**: proporcional a `log10(bps + 1)` (intervalo `2.5 px` a `18.0 px`). Quando `totals.estimatedBytes == true` (`nf_conntrack_acct=0`), a espessura usa automaticamente `log10(pps + 1)` e um banner compacto `NestedPanel(tone: SemanticTone.info)` avisa: *"Contadores de bytes do conntrack desativados neste host — larguras baseadas em pacotes/s."*
- **Velocidade e densidade de partículas**: mapeadas de forma não-linear para `bps`/`pps`, com teto de **6 partículas por fluxo** para manter legibilidade visual mesmo em picos de tráfego.

### 4.3 Controles, Filtros, Pausa e Painel de Detalhe

```text
+---------------------------------------------------------------------------------------------------+
| [Mapa*] [Tabela]   | [Ao vivo · 2 s ●] [1h] [24h] [7d]   | [|| Pausar] [Enquadrar] [Zoom - / +]   |
+---------------------------------------------------------------------------------------------------+
| [ Buscar IP, porta, país, regra...               ] [Filtros (1)]  (Todos)(Aceitos)(NAT)(Bloqueados)|
+---------------------------------------------------------------------------------------------------+
|                                                                  | +----------------------------+ |
|   ORIGENS           BORDA             ZONAS         DESTINOS     | | DETALHE DO FLUXO      [X]  | |
|                                                                  | | [Bloqueado] [Port Scan]    | |
|  [BR · AS28573] ====> [Borda] =====> [DMZ] =====> [nginx :443]   | | Origem: 185.220.101.4 (RU) | |
|   14,2 Mbps            nft            NAT          14,2 Mbps     | | Destino: WAN :22,23,445... | |
|                        18% CT                                    | | Taxa: 420 pps · 0 bps      | |
|  [VPN 10.8/24]  ----> [Borda] -----> [LAN] -----> [nas :445]     | | Regra: drop-wan-default    | |
|   2,1 Mbps                                                       | |                            | |
|                                                                  | | [Bloquear IP (24h) v]      | |
|  [⚠ 185.220.x] - - -> [✕ BARREIRA]                               | | [Filtrar este IP]          | |
|   420 pps (RU)         428 pps barrados                          | | [Abrir regra]              | |
|                                                                  | +----------------------------+ |
|  [ +142 outros fluxos além dos Top 40 · 580 Kbps aceitos · 2 pps barrados · Ver Top Talkers > ]  |
+---------------------------------------------------------------------------------------------------+
| [MetricLineChart 1: Vazão aceita (bps · verde)]  |  [MetricLineChart 2: Bloqueios (pps · verm.)] |
+---------------------------------------------------------------------------------------------------+
```

- **Indicador de `overflow` (além dos Top-40)**: quando `overflow.otherFlowsCount > 0`, uma faixa compacta no rodapé do mapa e da tabela mostra `"+N outros fluxos · X aceitos · Y pps bloqueados"` (`formatBps` + `formatPps`) com dois atalhos sob demanda (sem polling, §9): **"Ver conexões completas"** (`GET /api/firewall/targets/{id}/traffic/connections?page=&limit=&zone=&verdict=&ip=&port=`) e **"Top Talkers (15 min)"** (`GET /api/firewall/targets/{id}/traffic/top?by=talkers|ports|blocked|rules`, incluindo `asnOrg` quando GeoIP estiver ativo).
- **Pausar / Retomar (`Espaço`)**: congela o snapshot exibido no canvas e na tabela para inspeção sem pressa, **sem encerrar** o interesse SSE. Enquanto pausado, mostra selo `SemanticChip(tone: SemanticTone.warning, label: 'Pausado · 7 atualizações retidas')` e um clique em `"Retomar"` aplica imediatamente o último frame recebido.
- **Clique em fluxo ou nó**:
  - Desktop (`>= 1100 px`): abre painel lateral direito embutido (`340 px`) sem cobrir o mapa.
  - Tablet/Mobile (`< 1100 px`): abre `showAdaptiveFormSheet` com todas as mesmas informações e ações.
  - Exibe: IP/hostname (com link para `/devices/:id` se `deviceId != null`), país + ASN + organização (`country`, `asn`, `asnOrg` — omitido automaticamente no SSE apenas se o frame encostar em 6 KiB, sempre disponível nos endpoints sob demanda quando `capabilities.geoip`), porta + protocolo, **`natTarget`** (ex.: `203.0.113.5:443 → 192.168.1.20:8443`), regra responsável (`ruleId` resolvido pelo cache local do alvo + atalho `"Abrir regra"`), taxas (`formatBps`, `formatPps`, `conns`, `blockedHits`) e ações diretas (`Bloquear IP` para `admin`, `Liberar porta`, `Filtrar este IP`).
  - Atalhos sob demanda (`AGENTS.md` §9): **"Ver conexões completas"** (`GET .../traffic/connections`), **"Top Talkers 15 min"** (`GET .../traffic/top`) e **"Acertos por regra (14 d)"** (`GET .../traffic/rule-hits?days=14`, para auditoria de regras mortas).
- **Dois `MetricLineChart` separados por unidade (`ResponsiveGrid`, `xs: 1, md: 2`)**: como `MetricLineChart` possui eixo Y único (`yFormatter` único), **nunca** plotamos `allowedBps` (Mbps) e `blockedPps` (pps) no mesmo gráfico (o que achataria os bloqueios em zero e misturaria unidades). Usamos dois gráficos compactos lado a lado no desktop e empilhados no mobile:
  1. **Vazão aceita** (`allowedBps`, `SemanticTone.success`, `yFormatter: formatBps`).
  2. **Tráfego bloqueado** (`blockedPps`, `SemanticTone.error`, `yFormatter: formatPps`).
- **Alternador Temporal (`Ao vivo` | `6h` | `24h` | `7d` | `30d`)**:
  - Em `Ao vivo`: exibe o mapa animado alimentado por `firewall:traffic_snapshot` + `firewall:traffic_frame` + os dois `MetricLineChart` com a janela deslizante de 60s (`series[]`).
  - Em `6h` / `24h` / `7d` / `30d`: consulta sob demanda `GET /api/firewall/targets/{id}/traffic/history?from=&to=&granularity=1m|1h` + `GET .../traffic/top` + `GET .../traffic/rule-hits?days=14` (1 requisição ao trocar o período, zero polling), renderizando os dois `MetricLineChart` + ranking de top origens/regras/zonas e suspendendo a animação ao vivo.

### 4.4 Engenharia de Performance e Contrato SSE (Flutter Web & Android)

Seguindo exatamente a arquitetura comprovada de `TopologyCanvasView` e `TopologyEdgePainter` (`frontend/lib/features/network/topology/canvas/`):

```mermaid
flowchart LR
  SSE["GET /api/events/stream?interest=firewall_traffic"] -->|"firewall:traffic_snapshot e traffic_frame (<6KiB)"| Store["FirewallTrafficNotifier (Riverpod State)"]
  Store -->|"Atualiza targetRates e layout (2s/5s)"| Canvas["FirewallTrafficCanvas (RepaintBoundary)"]
  Ticker["AnimationController vsync (60fps web / 30fps mobile)"] -->|"repaint Listenable (ZERO setState)"| Painter["FirewallTrafficPainter (CustomPainter)"]
  Canvas --> Painter
  Media["MediaQuery.disableAnimationsOf + WidgetsBindingObserver"] -->|"Pausa em Reduce Motion ou background"| Ticker
```

Decisões concretas de desempenho:

1. **Desacoplamento SSE × Renderização**: o SSE entrega `firewall:traffic_frame` a cada `sampleIntervalMs` (`2000 ms` Debian / `5000 ms` OpenWrt / `2000 ms` MikroTik via Traffic Flow NetFlow/IPFIX ou `5000 ms` via `/ip/firewall/connection`, `< 6 KiB`, sem outbox). O `FirewallTrafficPainter` recebe `Animation<double>` em `super(repaint: flowAnimation)` dentro de um `RepaintBoundary` dedicado — **zero rebuild da árvore de widgets por frame**.
2. **Selo de fonte e cadência + FastTrack**: o cabeçalho do mapa exibe a fonte ativa (`"Conntrack + nft · 2 s"`, `"OpenWrt · 5 s"`, `"MikroTik Traffic Flow · 2 s"` ou `"MikroTik conexões · 5 s"`). Quando `capabilities.supportsTrafficFlowExport == true` e Traffic Flow ainda não estiver enviando para a central, exibe dica discreta para ativá-lo e ganhar granularidade maior; quando `routeros_fasttrack_detected` estiver presente, avisa que conexões aceleradas por FastTrack podem não contabilizar todos os pacotes nos contadores de filtro.
3. **Interpolação suave**: ao chegar novo frame com `sampleIntervalMs`, as espessuras das faixas e taxas exibidas interpolam suavemente (`lerp`) ao longo de `600 ms`, evitando "saltos" visuais especialmente em cadências de 5 s.
4. **Orçamento rígido de desenho**:
   - Máximo de **40 fluxos agregados** vindos do backend (`flows[]`) × máximo de **6 partículas** = ≤ 240 primitivas simples (`drawRRect` / `drawCircle`), sem `MaskFilter.blur` pesado (usar halos simples de cor translúcida como em `TopologyEdgePainter._paintTrafficAnts`).
   - Cache geométrico: curvas `Path` Bézier, pontos de barreira e `TextPainter` dos rótulos são recalculados apenas quando mudam `nodes[]`, `flows[]` ou o tamanho do viewport — nunca alocados em `paint()`.
   - Em Android ou telas compactas, o `Ticker` pode limitar repintura a ~30 fps quando a bateria estiver em modo economia ou quando houver > 25 fluxos ativos.
5. **Ciclo de vida limpo**:
   - `WidgetsBindingObserver` pausa o `AnimationController` quando o app/aba vai para segundo plano (`AppLifecycleState.paused`).
   - Ao sair da rota `/firewall/traffic`, `dispose()` chama o callback `_releaseInterest?.call()` capturado em `initState()` (nunca `ref.read(...)` em `dispose()`), encerrando imediatamente o coletor compartilhado no backend se não houver outros assinantes.

### 4.5 Acessibilidade e "Reduzir Movimento"

- **Reduzir movimento (`MediaQuery.disableAnimationsOf(context)`)**: quando ativo no SO/navegador, o `AnimationController` das partículas **não inicia** (`_syncAnimation()` respeita `disableAnimations`). As curvas Sankey continuam completas com espessura proporcional, traço sólido/tracejado, setas direcionais estáticas e barreira de bloqueio, mais selo discreto `"Movimento reduzido ativo"`. O operador também pode desligar partículas manualmente em um toggle local sem alterar a configuração do SO.
- **Modo Tabela (`SegmentedButton`: `Mapa` | `Tabela`)**: visão 100% equivalente em lista/tabela ordenável (Origem, País/ASN, Zona, Destino/Porta, NAT, Veredito, Regra, Vazão `formatBps`, Pacotes/s, Ações), ideal para leitores de tela, celular em modo retrato e auditoria minuciosa.
- **Semântica e teclado no Mapa**:
  - Cada nó e fluxo selecionado expõe `Semantics(button: true, label: 'Fluxo bloqueado de 185.220.101.4 para porta 22 TCP, 420 pacotes por segundo, regra drop-wan-default')`.
  - Atalhos: `Espaço` (pausar/retomar), `Tab` / setas (navegar entre nós e fluxos), `Enter` (abrir painel de detalhe), `+` / `-` / `0` (zoom / enquadrar), `Esc` (fechar detalhe / limpar seleção).

---

## 5. Editor de Regras: Modo Básico e Modo Avançado (`/firewall/rules`)

No topo de `/firewall/rules`, um `SegmentedButton<FirewallEditorMode>` alterna entre **Básico** e **Avançado** (preferência mantida na sessão). Ambos editam o **mesmo rascunho canônico** (`CanonicalRuleset`) — mudar de modo nunca descarta edições.

### 5.1 Modo Básico (Foco em Simplicidade e Zero Jargão)

Pensado para quem quer resolver tarefas reais sem precisar saber a diferença entre `hook input` e `chain forward_wan`.

#### A. Assistentes Guiados (Faixa superior em `ResponsiveGrid` de `ChoiceCard`s)

1. **Liberar porta / serviço**:
   - Passo 1: Serviço (chips rápidos: `HTTPS 443`, `HTTP 80`, `SSH 22`, `DNS 53`, `WireGuard 51820`, `PostgreSQL 5432`, `Personalizado` com porta/faixa + TCP/UDP).
   - Passo 2: Quem pode acessar? (`ChoiceCard`s: `Qualquer lugar (Internet)`, `Minha rede local (LAN)`, `Apenas VPN`, `IP ou faixa específica`).
   - Passo 3: Proteções opcionais (switch `Limitar rajadas / anti-brute-force` — `rateLimit`, switch `Registrar acessos no log`, validade temporária opcional `expiresAt` ex.: "Liberar SSH por 2 horas").
   - **Resumo em português em tempo real** (`NestedPanel(tone: SemanticTone.info)`): *"Permitir HTTPS (443/TCP) vindo de Qualquer lugar para este servidor, com registro de log."*
2. **Bloquear IP, faixa ou país**:
   - Escolha do alvo de bloqueio: `IP único ou faixa CIDR` ou `País (GeoIP)` (se `!capabilities.supportsGeoipCountry`, a opção País aparece desabilitada com explicação *"Base GeoIP não instalada ou indisponível para este alvo — use IP/CIDR ou instale o banco MMDB"*).
   - Direção: `Entrada (impedir acesso aqui)`, `Saída (impedir conexão para lá)` ou `Ambos`.
   - Duração: `1 hora`, `24 horas`, `7 dias`, `Permanente`.
   - Para IP/CIDR único (quando `capabilities.supportsDynamicQuickBlock == true`), oferece escolha transparente entre **Bloqueio rápido imediato (O(1), entra na hora sem recompilar regras)** e **Adicionar ao rascunho de regras**.
   - **Validação anti-lockout inline**: alerta imediatamente se o IP digitado for o IP atual da sessão do operador ou uma sub-rede de gerência.
3. **Redirecionar porta (Port Forward / NAT)**:
   - Porta externa (na zona `WAN`) + protocolo (`TCP`, `UDP`, `TCP+UDP`).
   - Equipamento interno: campo com autocomplete integrado aos dispositivos do NetMonitor (ou IP manual) + porta interna (pré-preenchida igual à externa).
   - Zona de destino (`destZone`, pré-selecionada como `lan` ou resolvida pela sub-rede do dispositivo — exigida no OpenWrt `config redirect`).
   - Opção **"Permitir acesso interno pelo IP público (Hairpin NAT)"** (`reflection: true`), exibindo aviso se `nat_reflection_emulated`.
4. **Modelos Prontos (Presets)**:
   - Abre sheet com `ChoiceCard`s revisáveis — **sempre adicionam ao rascunho** para o usuário conferir na prévia antes de aplicar:
     - *Servidor Web seguro* (libera 80/443 + mantém SSH restrito + bloqueia restante da entrada).
     - *Servidor Docker protegido* (preserva bridge/containers + expõe apenas portas escolhidas).
     - *Roteador OpenWrt seguro* (política WAN drop, LAN→WAN masquerade, anti-SYN flood, ICMP essencial).
     - *Roteador MikroTik seguro* (política WAN drop, proteção Winbox/SSH/API apenas pela LAN/VPN, preservação de regras manuais do Winbox, anti-scan).
     - *Liberar monitoramento via VPN WireGuard* (permite ICMP e SNMP vindos da interface `wg0`).
     - *Modo emergência (trancar entrada WAN)* (bloqueia novas conexões WAN preservando `managementGuard` e conexões estabelecidas).

#### B. Lista de Regras em Linguagem Humana

Cada regra canônica é apresentada em card limpo (ou linha compacta) legível por qualquer pessoa:

- **Frase principal**: ex. `"Permitir HTTPS (443/TCP) · Internet → DMZ"` ou `"Bloquear 185.220.101.0/24 · Entrada (expira em 18 h)"`.
- **Selos (`SemanticChip`)**: Ação (`Permitir` em `success`, `Bloquear` em `error`, `Rejeitar` em `caution`), Origem (`Assistente`, `Manual`, `Ameaça`, `Importada`, `Proteção do sistema` em `info`).
- **Contadores ao vivo** (quando `capabilities.supportsRuleCounters`): `"14,3 mil acessos · 1,4 GiB"` formatados via `formatCompactCount` e `formatBytes` (e selo discreto `"Sem acertos nos últimos 14 dias"` quando cruzado com `GET .../traffic/rule-hits?days=14`).
- **Controles**: `Switch` para ativar/desativar, botão Editar e Excluir. Regras com `origin == system_guard` (anti-lockout em `priority = -1000`) aparecem fixas no topo com cadeado (`Icons.lock_outline`) e tooltip *"Garante que você não perca acesso ao servidor — editável apenas nas opções de Proteção de Gerência"*.

### 5.2 Modo Avançado (Poder Total e Inspeção Nativa)

Sub-abas internas (via `AppTabBar` secundária ou chips de seção dentro de `/firewall/rules?mode=advanced`):

1. **Regras de Filtro (`rules`)**:
   - Tabela ordenável e **reordenável** (`ReorderableListView` com alça de arraste + botões acessíveis `↑`/`↓` por teclado para alterar `priority`, com opção de ordenar visualmente por Hits/Bytes sem alterar a ordem de avaliação — mostrando aviso *"Ordenação visual ativa; volte para 'Prioridade' para reordenar"*).
   - Colunas: `# Prioridade`, `Ativa`, `Nome & Origem`, `Direção` (`INPUT`/`FORWARD`/`OUTPUT`), `Família` (`v4`/`v6`/`dual`), `Zonas (Orig → Dest)`, `Origem` (suporta negação `!`), `Destino`, `Serviço / Portas / ICMP types`, `Ação`, `Opções` (ícones com tooltip para `rateLimit`, `log`, `schedule`, `expiresAt`), `Hits / Bytes`, `Ações`.
   - Formulário avançado (`showAdaptiveFormSheet`, `maxWidth: 720`) com todos os campos de `FirewallRule`: negação (`negate`), `icmpTypes`, seleção de `AddressGroup` / `ServiceGroup`, limite de taxa (`rateLimit`), configuração de log (`NM_FW:<id>:<verdict>` com limite anti-flood), agendamento (`schedule`) e expiração (`expiresAt`).
2. **NAT e Redirecionamentos (`natRules`)**:
   - Tabela dedicada para `PortForward` (com `srcDip`, `destZone`, `reflection`), `Masquerade` e `Snat`.
3. **Políticas Padrão e Proteção (`defaults` + `managementGuard`)**:
   - `SectionCard` com `AppDropdownFormField` para políticas padrão (`INPUT`, `OUTPUT`, `FORWARD`: `accept` / `drop` / `reject`), switches para `synFlood`, `dropInvalid`, `allowEstablished`, `allowLoopback`, `ipv6`.
   - `SectionCard` destacado (**Proteção Anti-Lockout**): portas SSH protegidas, CIDRs de gerência e confirmação visual de que a saída do agente para a central nunca é bloqueada. Desabilitar `managementGuard.enabled` exige confirmação explícita em `showConfirmActionDialog` **digitando o nome exato do alvo** (alinhado ao ADR 036 §5/§8); enquanto desativado, um banner crítico `NestedPanel(tone: SemanticTone.error)` permanece visível na Visão Geral, no topo de Regras e na Sheet de Prévia.
4. **Ruleset Gerado e Diagnósticos do Driver**:
   - Painel com `CodeViewer` (`frontend/lib/shared/widgets/code_viewer.dart`) exibindo os artefatos de `ApplyPlan.renderedArtifacts[]`:
     - Seletor de artefato (`SegmentedButton` / `AppDropdownFormField`): `nftables` (`netmonitor_fw.nft`), `uci_batch` (`firewall.uci`), `nftables_compiled` (saída de `fw4 print` no OpenWrt após dry-run) e **`routeros_script`** (comandos `/ip firewall ...`, `/ipv6 firewall ...`, `/interface list ...` com tag `nm:` para MikroTik RouterOS).
     - Alternador **`Arquivo completo` | `Diff unificado`** (`unifiedDiff`, com linhas `+` destacadas em `successContainer` e `-` em `errorContainer`).
   - Lista interativa de `warnings[]` e `blockers[]`: clicar em um item leva direto à regra ou zona que causou o diagnóstico.

### 5.3 Zonas, Objetos e Bloqueios Rápidos (`/firewall/objects`)

Organizada em 4 seções claras via `AppTabBar` interna:

1. **Zonas e Encaminhamentos (`zones` + `zoneForwardings`)**:
   - Cards por zona (`wan`, `lan`, `vpn`, `dmz`, `management`, `container`, `custom`), mostrando políticas da zona, `masquerade`, `mssClamping`, **interfaces de kernel** (`interfaces`, ex.: `eth0`, `wg0` ou membros de `/interface/list` no MikroTik) e — quando `capabilities.supportsLogicalNetworks == true` — **redes lógicas UCI** (`logicalNetworks`, ex.: `lan`, `wan`, `wg_nm`). No MikroTik, exibe selo indicando o mapeamento para `/interface/list` (`nm-zone-<nome>` ou lista existente vinculada).
   - Matriz visual simples de `zoneForwardings` (ex.: `LAN → WAN [Permitido]`, `VPN → LAN [Permitido]`, `WAN → LAN [Bloqueado]`), editável por cliques diretos.
2. **Grupos de Endereços (`addressGroups`)**:
   - Suporta IPv4, IPv6, CIDR, Range, MAC e País (ISO-2). Quando um grupo mistura IPv4 e IPv6, exibe chip informativo explicando o desdobramento determinístico automático (`<slug>_v4` e `<slug>_v6` — diagnóstico `ipset_mixed_family_split`).
3. **Grupos de Serviços (`serviceGroups`)**:
   - Combinações reutilizáveis de protocolo + portas/faixas (ex.: `Web = TCP 80, 443; UDP 443`).
4. **Bloqueios Rápidos Ativos (`firewall_quick_blocks`)**:
   - Lista em tempo real dos IPs/CIDRs inseridos via 1 clique (`nm_quick_block_{in,out}_{v4,v6}` no Debian, `nm_qb_{in,out}_{v4,v6}` no OpenWrt e `/ip/firewall/address-list` `list=nm-quick-block` / `nm-quick-block-egress` com `timeout=` nativo no MikroTik): IP, país/ASN, motivo/alerta de origem, direção (`Entrada`/`Saída`), estado (`applying | active | revoked | expired | failed`), tempo restante (`formatTimeSpan`, ex.: `"Expira em 21h 14m"` ou `"Permanente"`) e botão **`Desbloquear`** (`quick_unblock`, 1 clique com confirmação leve, apenas `admin`).

### 5.4 Mapeamento Transparente de Limitações por Driver (`DriverDiagnosticCode`)

A UI traduz os códigos tipados de `docs/firewall/drivers.md` e `DriverCapabilities` em feedback acionável — nunca silenciando incompatibilidades nem fazendo `if (driver == ...)`:

| `DriverDiagnosticCode` | Severidade na UI | Comportamento na tela |
| :--- | :--- | :--- |
| `openwrt_legacy_fw3` | `error` (Blocker) | Impede aplicação; exibe banner explicando exigência de OpenWrt 22.03+ (`fw4`). |
| `agent_isolated_netns` | `error` (Blocker) | Impede vínculo/aplicação quando o agente roda em container bridge isolado (ex.: agente local padrão do `docker-compose.yml`); orienta usar o binário nativo systemd (`AmbientCapabilities=CAP_NET_ADMIN`, recomendado) ou container opt-in com `network_mode: host` + `CAP_NET_ADMIN`. |
| `agent_missing_cap_net_admin` | `error` (Blocker) | Impede inspeção/aplicação quando o agente no host não tem `CAP_NET_ADMIN`; mostra o trecho de unit systemd (`AmbientCapabilities=CAP_NET_ADMIN`) ou opção equivalente para habilitar e botão `"Verificar novamente"`. |
| `openwrt_uncommitted_uci_changes` | `error` (Blocker) | Impede aplicação quando há alterações UCI não comitadas no roteador; orienta o operador a revisar/comitar ou reverter via LuCI/SSH antes de aplicar. |
| `openwrt_redirect_missing_dest_zone` | `error` (Blocker) | Validação inline no Port Forward: exige selecionar a zona de destino (`destZone`) antes de aplicar. |
| `management_guard_violation` | `error` (Blocker) | Impede aplicação (botão desabilitado); destaca a regra que conflita com a porta SSH, CIDR de gerência ou saída do agente com botão para corrigir. |
| `coexistence_manager_active` | `warning` | Banner informando `ufw`/`firewalld` ativo e seletor de modo (`ObserveOnly` / `CoexistIsolatedTable` / `TakeoverAfterImport`) quando `capabilities.supportsCoexistenceModes == true`. |
| `coexistence_iptables_legacy_active` | `warning` | Alerta que há regras em `iptables-legacy` coexistindo com `nftables`, recomendando migrar para `iptables-nft` ou operar em modo observação/coexistência. |
| `coexistence_docker_detected` | `info` | Chip informativo confirmando preservação automática das chains do Docker. |
| `mikrotik_unmanaged_rules_present` | `info` | Selo *"Regras externas preservadas"* (`supportsPartialManagedScope`): explica que regras sem tag `nm:` (criadas no Winbox) não serão tocadas. |
| `routeros_dry_run_static_only` | `info` | Na prévia (`!supportsDryRunNative`), indica *"Validação estática + pré-requisitos verificados no equipamento (dry-run nativo indisponível no RouterOS)"*. |
| `routeros_non_atomic_apply` | `info` | Na prévia (`!supportsAtomicCommit`), explica que as regras são aplicadas em sequência preservando a proteção anti-lockout no topo + rollback agendado em `/system/scheduler`. |
| `routeros_legacy_v6_limited` | `warning` | Alerta que RouterOS < 7.12 não suporta chave SSH `ed25519`: exige credencial de sessão (`DeviceAccessDialog`) para ações manuais e não executa coleta/drift 24/7. |
| `routeros_fasttrack_detected` | `warning` | Avisa na tela de Regras e no Mapa de Tráfego que conexões em FastTrack podem ignorar contadores de filtro (sugere ativar Traffic Flow). |
| `routeros_ipv6_disabled` | `warning` / `error` | Desabilita criação de regras IPv6 ou sinaliza regras IPv6 existentes quando o pacote IPv6 está desativado no RouterOS. |
| `ipset_entry_limit_exceeded` | `error` (Blocker) | Impede aplicação quando um grupo/país excede o limite seguro de entradas de RAM do roteador (OpenWrt/MikroTik), sugerindo reduzir a lista ou restringir países. |
| `unsupported_geoip_database` | `warning` / `error` | Desabilita seleção por país no assistente (ou sinaliza a regra importada) com link de ajuda para instalar base GeoIP. |
| `unsupported_mac_in_output` | `error` (Blocker) | Validação inline no formulário: proíbe filtro por MAC na direção `OUTPUT`. |
| `unsupported_schedule_timezone` | `warning` | Avisa que o alvo aplica agendamento em UTC (ou fuso do roteador) e mostra o horário convertido. |
| `unsupported_fqdn_static_only` | `warning` | Informa que o hostname foi resolvido para IPs estáticos no momento da compilação. |
| `openwrt_zone_interface_unresolved` | `warning` | Alerta que a interface informada não mapeia para rede lógica UCI e será gravada como `list device`. |
| `openwrt_established_always_on` / `openwrt_loopback_always_on` | `info` | Mostra os switches `allowEstablished` e `allowLoopback` travados como ativos com tooltip explicando que o `fw4` sempre preserva essas regras. |
| `service_group_expanded` | `info` | Informa discretamente no diff que o grupo de serviços foi expandido em múltiplas regras nativas no alvo. |
| `ipset_mixed_family_split` | `info` | Mostra selo discreto confirmando divisão automática em `<slug>_v4` e `<slug>_v6`. |
| `nat_reflection_emulated` | `info` | Avisa no Port Forward que hairpin NAT será emulado por regras auxiliares neste alvo. |
| `management_guard_injected` | `info` | Exibido no cartão verde de Proteção Anti-Lockout na prévia. |
| `rule_expired_omitted` | `info` | Marca a regra na lista como *"Expirada (não enviada ao equipamento)"* com botão `"Limpar expiradas"`. |
| `drift_detected` | `warning` | Banner no topo do alvo com 3 opções: Ver diferenças / Importar / Reaplicar. |

---

## 6. Fluxo Seguro de Aplicar (Diff, Dry-Run, Commit-Confirm e Rollback)

Alterar um firewall remoto é a operação mais crítica de toda a aplicação. O fluxo foi desenhado para tornar **praticamente impossível** o operador se trancar para fora de um servidor ou roteador.

### 6.1 Máquina de Estados na UI

```mermaid
stateDiagram-v2
  [*] --> Sincronizado
  Sincronizado --> RascunhoLocal: Edita regra / assistente / preset
  RascunhoLocal --> Sincronizado: Descartar rascunho
  RascunhoLocal --> PreviaDiff: Clicar "Revisar e aplicar"
  PreviaDiff --> ValidandoDryRun: Executa compile() + dry_run()
  ValidandoDryRun --> Bloqueado: blockers[] ou erro dry_run
  Bloqueado --> RascunhoLocal: Corrigir regra
  ValidandoDryRun --> ProntoParaAplicar: dry_run OK
  ProntoParaAplicar --> Aplicando: POST apply (baseStateHash)
  Aplicando --> ConflitoDrift: HTTP 409 (estado mudou no alvo)
  ConflitoDrift --> PreviaDiff: Recarregar observado e revisar
  Aplicando --> AguardandoConfirmacao: ApplyReceipt (autoRollbackArmed=true)
  AguardandoConfirmacao --> Sincronizado: POST confirm (antes de confirmDeadline)
  AguardandoConfirmacao --> RevertidoManual: Clicar "Reverter agora"
  AguardandoConfirmacao --> RevertidoAuto: Timeout / queda de acesso (watchdog local)
  RevertidoManual --> RascunhoLocal: Rascunho preservado para ajuste
  RevertidoAuto --> RascunhoLocal: Alerta claro + rascunho preservado
```

### 6.2 Passo a Passo da Experiência

1. **Barra persistente de rascunho**: sempre que houver mudanças não aplicadas no alvo atual, uma barra contrastada (`NestedPanel(tone: SemanticTone.info)`) fica visível acima do conteúdo:
   - `"3 alterações não aplicadas neste alvo (2 adicionadas, 1 modificada)"` + botões **`Descartar`** (com `showConfirmActionDialog`) e **`Revisar e aplicar`** (`FilledButton`).
   - Se o usuário navegar para outra tela com rascunho pendente, o rascunho fica guardado na sessão (ou como revisão `draft` no backend) com aviso em `SnackBar`, seguindo o mesmo cuidado de `TopologyPage._warnDraftKept`.
2. **Sheet de Prévia, Diff e Dry-Run (`showAdaptiveFormSheet`, `maxWidth: 820`)**:
   - **Bloco 1 — Proteção Anti-Lockout**:
     - Quando `managementGuardSummary.enabled == true`: `NestedPanel(tone: SemanticTone.success)` listando explicitamente portas SSH preservadas, CIDRs de gerência, saída do agente para a central e `ESTABLISHED/RELATED`.
     - Quando `managementGuardSummary.enabled == false`: `NestedPanel(tone: SemanticTone.error)` alertando *"Proteção Anti-Lockout desativada neste alvo — risco alto de perda permanente de acesso"*, exigindo checkbox de ciência antes de habilitar o botão Aplicar.
   - **Bloco 2 — Resumo de Alterações (`changes[]`)**: lista legível por seção (`Regras`, `NAT`, `Zonas`, `Políticas`) com badges `+ Adicionada` (`success`), `~ Alterada` (`warning`, mostrando antes → depois), `- Removida` (`error`).
   - **Bloco 3 — Validação no Equipamento (`dry_run`)**: executada automaticamente ao abrir a prévia (`nft -c -f` no Debian, `fw4 check` no OpenWrt, ou validação estática + conferência de pré-requisitos quando `!capabilities.supportsDryRunNative`, caso do RouterOS), exibindo `StatusIndicator` (`"Sintaxe validada no equipamento"` em `success`, `"Pré-requisitos verificados (dry-run nativo indisponível)"` em `info`, ou erro detalhado em `error`), além de `warnings[]` e `blockers[]`.
   - **Bloco 4 — Código nativo expansível (`ExpansionTile` + `CodeViewer`)**: mostra o `unifiedDiff` real do arquivo `nftables`, `uci_batch` (e `fw4 print` se OpenWrt) ou `routeros_script` (MikroTik).
   - **Bloco 5 — Modo de aplicação**:
     - Quando `requiresCommitConfirm == true` (padrão para mudanças estruturais): opção fixa **"Aplicação segura com confirmação"** + seletor de prazo (`30 s` | **`60 s` (recomendado)** | `120 s`), explicando o mecanismo de rollback local (watchdog no agente/OpenWrt ou `/system/scheduler` no RouterOS).
     - Quando `requiresCommitConfirm == false`: mantém commit-confirm ligado por padrão, com checkbox opcional para aplicar diretamente.
   - Se houver qualquer `blocker` ou falha no `dry_run`, o botão **`Aplicar alterações`** fica desabilitado com explicação direta do porquê.

```text
WIREFRAME — SHEET DE PRÉVIA & DIFF
+---------------------------------------------------------------------------------+
| Revisar e aplicar · app-prod-01 (Debian nftables)                           [X] |
| Revisão v11 -> v12 · Validação concluída no equipamento                         |
+---------------------------------------------------------------------------------+
| [✓ Proteção Anti-Lockout ativa                                                ] |
| [  SSH (:22), gerência (10.8.0.0/24), saída do agente e conexões ativas OK.   ] |
+---------------------------------------------------------------------------------+
| Alterações (3):                                                                 |
|  [+] Regra: Permitir HTTPS (443/TCP) de Internet -> DMZ                         |
|  [~] Política INPUT: accept -> drop                                             |
|  [-] Regra: Teste temporário porta 8080                                         |
|                                                                                 |
| [!] 1 aviso: nat_reflection_emulated — Hairpin NAT emulado por regra auxiliar.  |
| [> Ver diff nativo (netmonitor_fw.nft · +14 / -3 linhas) ]                      |
+---------------------------------------------------------------------------------+
| Prazo de confirmação anti-lockout:  ( 30 s ) [ 60 s * ] ( 120 s )               |
| Se você perder acesso após aplicar, o servidor volta sozinho para a v11.        |
+---------------------------------------------------------------------------------+
|                                            [Cancelar]  [Aplicar com segurança]  |
+---------------------------------------------------------------------------------+
```

3. **Faixa Fixa de `commit-confirm` (Contagem Regressiva Sem `Timer.periodic`)**:
   - Assim que `POST apply` retorna `ApplyReceipt` (`transactionId`, `confirmDeadline`, `autoRollbackArmed: true`), a UI exibe uma **faixa fixa de alta visibilidade** (`NestedPanel(tone: SemanticTone.caution)`) no topo de `FirewallLayoutScaffold` (permanece visível em qualquer aba do Firewall e também na Visão Geral se o usuário trocar de aba):

```text
+---------------------------------------------------------------------------------+
| [⏱] ALTERAÇÕES APLICADAS — CONFIRME PARA MANTER (reversão automática em 47 s)   |
| [=============================----------------]                                 |
| Teste seu acesso agora. Se a conexão cair, o equipamento voltará para a v11.    |
|                    [ Reverter agora ]   [ ✓ Confirmar alterações ]              |
+---------------------------------------------------------------------------------+
```

   - **Implementação conforme `solid_dry_conventions_test.dart` e imune a clock skew**: um widget dedicado `CommitConfirmBanner` (`SingleTickerProviderStateMixin`) **não** calcula o prazo a partir de `confirmDeadline.difference(DateTime.now())` cru (que falharia se o relógio do celular/navegador divergir do servidor). Ele ancora o `AnimationController` / `Ticker` em **`remainingSecs`** (ou offset `confirmDeadline - serverNow`) entregue em `ApplyReceipt` / `firewall:apply_progress` combinado ao tempo decorrido monotônico local (`Ticker` elapsed), reancorando sempre que chegar novo evento SSE — **zero `Timer.periodic`**.
   - **Sincronização multi-aba via SSE**: se outro administrador confirmar ou reverter em outra aba, ou se o watchdog local disparar rollback, o evento `firewall:apply_progress` encerra o banner na hora com feedback claro (`"Revisão v12 confirmada."` em `success` ou `"Prazo expirado — firewall restaurado automaticamente para a revisão v11."` em `warning`, preservando o rascunho para o operador corrigir).
   - **Queda de conexão durante a contagem**: se o próprio acesso à central/alvo cair, o SSE indica reconexão; ao voltar (depois que o watchdog local reverteu o firewall), `listenStreamReconnect` recarrega o estado e mostra o painel explicando que o anti-lockout salvou o acesso.

4. **Histórico e Rollback sob demanda (`/firewall/history`)**:
   - Lista todas as `firewall_revisions` do alvo (versão, autor, data `formatShortDateTime`, origem, resumo de mudanças, status `confirmed` / `rolled_back` / `failed`).
   - Permite comparar quaisquer duas revisões lado a lado (diff canônico + `CodeViewer` com `unifiedDiff`) e clicar em **`Restaurar esta revisão`**, que abre o mesmo fluxo seguro de **Prévia + Commit-Confirm** (nunca aplica às cegas).

---

## 7. Alertas de Ameaça e Ação de 1 Clique (`/firewall/alerts` e `/alerts`)

Os alertas de segurança vivem no motor único de alertas (`alert_events`, `eventType == 'firewall_threat'`), aparecendo tanto na Central `/alerts` quanto filtrados na aba `/firewall/alerts`.

### 7.1 Apresentação dos 8 Tipos de Ameaça (`threatKind`)

| `threatKind` | Título amigável | Ícone | Tom padrão | Evidência exibida no card | Ação principal (1 clique) |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `port_scan` | Varredura de portas | `Icons.radar` | `warning` | `IP origem · N portas distintas em Xs` | **Bloquear IP (24h)** |
| `brute_force` | Tentativa de força bruta | `Icons.password_outlined` | `error` | `IP origem · N tentativas em :22/SSH, :8291/Winbox ou :8728/API` | **Bloquear IP (24h)** |
| `flood_ddos` | Sobrecarga / Flood | `Icons.bolt_outlined` | `error` | `SYN/UDP pps · % uso do conntrack` | **Bloquear origem** / **Ver tráfego** |
| `unusual_destination` | Destino incomum / reputação | `Icons.public_off_outlined` | `warning` | `IP destino · País/ASN · Feed` | **Bloquear saída (24h)** |
| `hourly_baseline_deviation` | Desvio do padrão horário | `Icons.trending_up` | `warning` | `Volume atual vs. média do horário (Z-score)` | **Ver tráfego filtrado** |
| `new_exposed_service` | Novo serviço exposto na WAN | `Icons.lock_open_outlined` | `warning` | `Porta/proto recebendo tráfego WAN` | **Aprovar serviço** ou **Bloquear porta** |
| `config_drift` | Regras alteradas fora do sistema | `Icons.difference_outlined` | `warning` | `Resumo de itens divergentes` | **Revisar drift** |
| `suspicious_egress_beacon` | Comunicação periódica suspeita | `Icons.cell_tower` | `error` | `Host interno → destino externo · intervalo regular` | **Bloquear destino** / **Isolar saída** |

### 7.2 Fluxo de Ação de 1 Clique ("Bloquear IP")

```text
+---------------------------------------------------------------------------------+
| [Crítico] Tentativa de força bruta · app-prod-01                       há 2 min |
| 185.220.101.4 (RU · AS205100) tentou 48 conexões em :22/TCP em 60 s.            |
|                                                                                 |
| [ 🚫 Bloquear 185.220.101.4 (24h) v ] [ Ver no mapa ] [ Silenciar ] [ Reconh. ] |
+---------------------------------------------------------------------------------+
```

- **1 clique rápido e escopo multi-alvo (`allowFleetApply`)**: clicar em **`Bloquear 185.220.101.4 (24h)`** (Split button / menu compacto com TTL pré-selecionado de `suggestedActions[].defaultTtlSecs`) dispara `POST /api/firewall/targets/{id}/quick-blocks` imediatamente (ou abre confirmação de 1 toque em mobile para evitar toque acidental ao rolar). A seta `v` ao lado permite escolher `1 hora`, `24 horas`, `7 dias` ou `Permanente` (`ttlOptionsSecs: [3600, 86400, 604800, null]`). Quando `suggestedActions[].allowFleetApply == true` (ex.: varredura horizontal detectada em múltiplos alvos), o popover exibe o checkbox opcional **"Aplicar em todos os alvos elegíveis (N)"**, indicando quais alvos receberão o bloqueio e quais serão ignorados (`offline` / `no_permission` / somente leitura).
- **Feedback imediato e reversível**: ao concluir (execução O(1) em `nm_quick_block_{in,out}_{v4,v6}` no Debian, `nm_qb_{in,out}_{v4,v6}` no OpenWrt ou `/ip/firewall/address-list` `list=nm-quick-block` / `nm-quick-block-egress` com `timeout=` nativo no MikroTik), o botão muda para selo **`Bloqueado · 24h`** (`SemanticTone.success`) e exibe `SnackBar` com ação **`Desfazer`** (`quick_unblock`).
- **Trava anti-lockout (`HTTP 422`)**: se o IP colidir com `managementGuard`, IP da central, túnel VPN ou `client_addr` da sessão, exibe `InlineErrorPanel` claro explicando o bloqueio de segurança.
- **Gestão de ruído e Listas de Reputação**: na aba `/firewall/alerts`, seções secundárias (ou botão de atalho no topo) permitem gerenciar:
  1. **Serviços expostos conhecidos** (`firewall_known_services`, aprovados via 1 clique);
  2. **Exceções / Supressões** (`firewall_threat_suppressions`, com prazo opcional), evitando fadiga de alertas;
  3. **Listas de Reputação opcionais** (`firewall_reputation_feeds` — Spamhaus DROP, FireHOL L1, Feodo, ET, Tor), também expostas em **Configurações › Segurança / Rede** via `SettingsCardContribution` (apenas `admin`), mostrando status de cada lista, total de entradas em memória, última sincronização, toggle liga/desliga e botão `"Sincronizar agora"`.

---

## 8. Matriz de Estados: Vazios, Erro, Offline, Sem Permissão e Degradação

| Cenário / Estado | Componente canônico | Mensagem e ação para o usuário |
| :--- | :--- | :--- |
| **Nenhum alvo configurado** | `EmptyStateView` + `ChoiceCard`s | *"Nenhum servidor ou roteador configurado no Firewall."* Três cartões diretos para conectar **Servidor Linux (Debian)**, **Roteador OpenWrt** ou **Roteador MikroTik (RouterOS)** (ou mensagem informativa se `!isAdmin`). |
| **Alvo `no_permission` (Debian sem `firewall_read` nem `firewall` em `AGENT_ALLOW`)** | `NestedPanel(tone: SemanticTone.warning)` + `AgentAllowLine` | Explica que a política local do agente é soberana (`AGENTS.md §7`), oferece seletor rápido entre copiar `firewall_read` (somente monitoramento/drift) ou `firewall` (gestão completa, que inclui leitura) usando `buildAgentAllowLine` + botão `"Verificar novamente"`. |
| **Alvo Debian apenas com `firewall_read` (sem `firewall`)** | `SemanticChip(tone: SemanticTone.info)` + `AgentAllowLine` sob demanda | Permite ver tráfego ao vivo, regras importadas, drift e rodar `dry_run`. Botões de aplicar/bloquear ficam desabilitados com atalho *"Habilitar escrita no agente"* exibindo a linha `AGENT_ALLOW=...,firewall`. |
| **Alvo Debian em container isolado (`agent_isolated_netns`) ou sem `CAP_NET_ADMIN` (`agent_missing_cap_net_admin`)** | `NestedPanel(tone: SemanticTone.error)` + `CodeViewer` curto | Explica que alterar firewall de dentro de um container bridge isolado (como o agente local padrão do `docker-compose.yml`) não protege o host; orienta instalar o agente nativo via systemd (`AmbientCapabilities=CAP_NET_ADMIN`, recomendado) ou container opt-in com `network_mode: host` + `CAP_NET_ADMIN`, com botão `"Verificar novamente"`. |
| **Alvo OpenWrt / MikroTik sem acesso dedicado SSH (ADR 016)** | `NestedPanel(tone: SemanticTone.warning)` | Informa que falta chave SSH dedicada (`ed25519` no RouterOS ≥ 7.12 ou Dropbear no OpenWrt) e oferece botão `"Configurar acesso no dispositivo"` (`/devices/:id?tab=overview`). Em RouterOS < 7.12 (`routeros_legacy_v6_limited`), abre `DeviceAccessDialog` sob demanda quando o operador acionar inspeção/aplicação manual. |
| **Alvo OpenWrt `fw3` legado (`openwrt_legacy_fw3`)** | `NestedPanel(tone: SemanticTone.error)` | Explica que apenas OpenWrt 22.03+ (`fw4`/nftables) é suportado para edição; mantém leitura de alertas de syslog se configurado. |
| **Alvo `unmanaged` (primeiro vínculo)** | `SectionCard` de boas-vindas do alvo | Oferece **Importar regras atuais (recomendado, sem alterar o equipamento)** ou **Começar de um modelo pronto**, sempre passando por prévia. |
| **Alvo `offline`** | `StatusIndicator.fromStatus('offline')` + chip `Último dado` | Mostra último snapshot conhecido com aviso claro de que os dados não são ao vivo (igual `DockerLayoutScaffold`); desabilita `dry_run`, `apply` e `quick_block`. |
| **Alvo `drift`** | `NestedPanel(tone: SemanticTone.warning)` | *"Alterações externas detectadas."* Botões: `Ver diferenças`, `Importar do equipamento`, `Reaplicar do NetMonitor`. |
| **Tráfego sem fluxos ativos / `syslogDrops == false`** | `EmptyStateView` ou aviso inline | Diferencia *"Nenhum tráfego no filtro atual"* (botão `Limpar filtros`) de *"Logs de bloqueio não habilitados"* (explica que drops aparecerão após habilitar log nas regras). |
| **Papel `viewer` ou `operator`** | `SemanticChip(tone: SemanticTone.info)` no cabeçalho | Indica `"Somente leitura"` (`viewer`) ou `"Operador · Prévia e alertas"` (`operator`). Botões restritos a `admin` ficam ocultos ou desabilitados com tooltip explícito — nunca dispara 403 inesperado. |
| **Erro de API / Rede** | `ErrorStateView` (página) / `InlineErrorPanel` (parcial) | Mensagem amigável via `describeError(err)` + botão `"Tentar novamente"`. Erro parcial numa aba nunca derruba o restante da tela. |
| **Queda de SSE** | Chip `Reconectando...` (`SemanticTone.warning`) | Usa reconexão automática do `EventSource` + `listenStreamReconnect` para reidratar ao voltar. Zero polling de fallback. |

---

## 9. Arquitetura Frontend, Catálogo DRY e Novos Widgets (SRP)

### 9.1 Reutilização Obrigatória do Código Existente (DRY)

| Componente / Utilitário existente | Caminho no repositório | Uso no módulo Firewall |
| :--- | :--- | :--- |
| `SectionCard`, `NestedPanel`, `ChoiceCard` | `frontend/lib/shared/widgets/` | Cards de alvos, painéis de aviso/anti-lockout, assistentes e presets |
| `AppTabBar` / `AppTabBar.pinned` | `frontend/lib/shared/widgets/app_tab_bar.dart` | Navegação fixa das 6 abas do Firewall e sub-abas de Zonas/Objetos |
| `AppDropdownFormField` | `frontend/lib/shared/widgets/app_dropdown_form_field.dart` | Seletor de alvo (com `ValueKey`), zonas, protocolos, políticas e artefatos |
| `UnifiedFilterBar` | `frontend/lib/shared/widgets/unified_filter_bar.dart` | Busca, chips rápidos, sheet de filtros e ordenação em Visão Geral, Tráfego, Regras e Ameaças |
| `KpiCard` | `frontend/lib/shared/widgets/kpi_card.dart` | KPIs da frota e contadores de tráfego com `tabularFigures` |
| `SemanticChip`, `StatusIndicator` | `frontend/lib/shared/widgets/` | Vereditos, severidades, drivers, status dos alvos e origem das regras |
| `showAdaptiveFormSheet` | `frontend/lib/shared/widgets/adaptive_form_sheet.dart` | Assistentes do modo básico, formulário avançado, prévia/diff e detalhe mobile |
| `showConfirmActionDialog` | `frontend/lib/shared/widgets/confirm_action_dialog.dart` | Descartar rascunho, excluir regra/objeto, reverter agora |
| `CodeViewer` | `frontend/lib/shared/widgets/code_viewer.dart` | Visualização e cópia de `nftables`, `uci_batch`, `fw4 print`, `routeros_script` e `unifiedDiff` |
| `MetricLineChart` | `frontend/lib/shared/widgets/metric_line_chart.dart` | Dois gráficos separados por unidade: Vazão aceita (`bps`) e Bloqueios (`pps`), ao vivo 60s e histórico 6h–30d |
| `ResponsiveGrid`, `ResponsiveFieldRow` | `frontend/lib/shared/widgets/responsive_grid.dart` | Grades responsivas mobile-first e linhas de campos em formulários |
| `AdaptiveActionsBar` | `frontend/lib/shared/widgets/adaptive_actions_bar.dart` | Ações primárias e overflow nos cards de alvo e painéis de detalhe |
| `EmptyStateView`, `ErrorStateView`, `LoadingStateView`, `InlineErrorPanel` | `frontend/lib/shared/widgets/` | Todos os estados de carregamento, vazio e erro |
| `KeyValueRow` | `frontend/lib/shared/widgets/key_value_row.dart` | Detalhes do fluxo (IP, ASN, `natTarget`, regra, hash de revisão) com cópia |
| `AgentAllowLine` + `buildAgentAllowLine` | `frontend/lib/features/servers/widgets/agent_allow_line.dart` + `frontend/lib/features/core/models/agent_permission_models.dart` | Orientação de permissões `firewall_read` e `firewall` (adicionar ambas em `agentPermissionsCatalog` como `sensitive: true` e promover `AgentAllowLine` para `lib/shared/widgets/` para respeitar isolamento ADR 017) |
| `DeviceAccessHost` / `DeviceAccessDialog` | `frontend/lib/shared/device_access/device_access.dart` | Prompt de credencial temporária de sessão (`ask`, 30 min em memória) para RouterOS 6.x legado (ADR 016) sem jamais persistir senha nem cruzar fronteira de área |
| `formatBps`, `formatBytes`, `formatCompactCount`, `formatShortDateTime`, `formatRelativeTime`, `formatTimeSpan` | `frontend/lib/core/utils/formatters.dart` | Toda formatação numérica e temporal (`formatCompactCount` já existe em L236; adicionar apenas `formatPps` neste arquivo canônico, nunca formatadores locais) |
| `describeError` | `frontend/lib/core/utils/error_utils.dart` | Mensagens de erro em toda a camada visual |
| `SseService.acquireInterest` + `listenStreamReconnect` | `frontend/lib/core/realtime/` | Interesse `firewall_traffic` sob demanda e resync em reconexão |
| `alertSeverityTone` / `alertStatusPresentation` | `frontend/lib/features/core/presentation/alerts/alert_presentation.dart` | Consistência visual com a Central de Alertas |

> **Nota de fronteira DRY (`AgentAllowLine`):** hoje `AgentAllowLine` mora em `features/servers/widgets/agent_allow_line.dart`, embora o catálogo `agent_permission_models.dart` já viva em `features/core/models/`. Como `solid_dry_conventions_test.dart` proíbe `firewall` de importar `servers`, na implementação deve-se promover `AgentAllowLine` para `frontend/lib/shared/widgets/agent_allow_line.dart` (re-exportado por `widgets.dart`), eliminando duplicação entre Servidores e Firewall.

### 9.2 Estrutura Proposta em `frontend/lib/features/firewall/` (SRP)

Cada arquivo tem uma única responsabilidade clara:

```text
frontend/lib/features/firewall/
├── models/
│   ├── firewall_target_models.dart      # FirewallTargetSummary, DriverCapabilities, PendingTx
│   ├── firewall_ruleset_models.dart     # CanonicalRuleset, Zone, Rule, NatRule, AddressGroup, ServiceGroup
│   ├── firewall_plan_models.dart        # ApplyPlan, ApplyReceipt, DriverDiagnostic, RenderedArtifact, Revision
│   └── firewall_traffic_models.dart     # TrafficSnapshot, TrafficFrame, TrafficNode, TrafficFlow, QuickBlock
├── providers/
│   ├── firewall_targets_provider.dart   # Lista de alvos, alvo selecionado, SSE snapshot/target_updated/apply_progress
│   ├── firewall_ruleset_provider.dart   # Rascunho local, compile/dry_run, apply/confirm/rollback, drift, histórico
│   ├── firewall_traffic_provider.dart   # Estado do mapa/tabela, buffer de pausa, histórico sob demanda
│   └── firewall_threats_provider.dart   # Filtros de alertas firewall_threat, quick_block/unblock, known_services/suppressions
├── pages/
│   ├── firewall_layout_scaffold.dart    # Cabeçalho, seletor de alvo, AppTabBar.pinned, CommitConfirmBanner
│   ├── firewall_overview_page.dart      # /firewall
│   ├── firewall_traffic_page.dart       # /firewall/traffic (acquireInterest('firewall_traffic'))
│   ├── firewall_rules_page.dart         # /firewall/rules (Básico / Avançado)
│   ├── firewall_objects_page.dart       # /firewall/objects (Zonas, Grupos, Quick Blocks)
│   ├── firewall_alerts_page.dart        # /firewall/alerts
│   └── firewall_history_page.dart       # /firewall/history
├── canvas/
│   ├── firewall_traffic_layout.dart     # Cálculo puro das 4 colunas, posições e curvas Bézier (testável sem widget)
│   ├── firewall_traffic_painter.dart    # CustomPainter com repaint: Animation<double> + barreira de bloqueio
│   └── firewall_traffic_canvas.dart     # InteractiveViewer, RepaintBoundary, teclado, Semantics, Reduce Motion
├── widgets/
│   ├── firewall_target_card.dart        # Card de alvo na Visão Geral
│   ├── firewall_commit_confirm_banner.dart # Contagem regressiva via Ticker/AnimationController (zero Timer.periodic)
│   ├── firewall_apply_preview_sheet.dart   # Diff estruturado + anti-lockout + dry_run + CodeViewer
│   ├── firewall_drift_banner.dart       # Banner e diálogo de resolução de drift
│   ├── firewall_basic_wizards.dart      # Assistentes: Liberar porta, Bloquear IP/país, Port Forward, Presets
│   ├── firewall_rule_form_sheet.dart    # Formulário avançado de regra e NAT
│   ├── firewall_ruleset_diff_viewer.dart # CodeViewer com seletor de artefato + destaque de diff unificado
│   ├── firewall_traffic_detail_panel.dart # Painel lateral/sheet de inspeção de fluxo ou nó
│   ├── firewall_quick_block_popover.dart  # Seletor rápido de TTL + allowFleetApply + bloqueio 1 clique + tratamento 422
│   ├── firewall_reputation_feeds_card.dart # Gestão de listas de reputação (SettingsCardContribution + atalho em Ameaças)
│   └── firewall_add_target_sheet.dart   # Assistente para vincular Debian (agente), OpenWrt ou MikroTik (SSH dedicado)
└── utils/
    ├── firewall_presentation.dart       # Rótulos PT-BR, frases humanas de regras, cores semânticas, diagnósticos
    └── firewall_alert_actions.dart      # AlertActionContribution compartilhada com core_area.dart
```

---

## 10. Alternativas Descartadas e Riscos

### 10.1 Alternativas Descartadas

| Alternativa | Decisão | Por quê |
| :--- | :---: | :--- |
| **Grafo livre de força (force-directed) para tráfego** | Descartada | Com 20–40 fluxos dinâmicos a cada 2 s, nós saltam na tela, dificultando leitura e clique; o Sankey em 4 colunas (Origens → Borda → Zonas → Destinos) tem leitura imediata e posições estáveis. |
| **Animação via `setState` por frame ou widgets individuais por partícula** | Descartada | Causa jank no Flutter Web (CanvasKit) e alto consumo de bateria no Android. `CustomPainter` + `RepaintBoundary` + `super(repaint: animation)` (molde de `TopologyEdgePainter`) garante 60 fps estáveis. |
| **Três telas separadas para "Firewall Linux", "OpenWrt" e "MikroTik"** | Descartada | Quebra o modelo de driver canônico, triplica código (viola DRY) e obriga o operador a aprender três UX diferentes; diferenças pontuais são expressas por `DriverCapabilities` e `DriverDiagnosticCode`. |
| **Aplicar mudança imediatamente ao salvar uma regra** | Descartada | Alto risco de lockout acidental e múltiplas recompilações seguidas; o modelo de **rascunho → prévia/diff + dry-run → commit-confirm** é o padrão ouro de segurança em roteadores/firewalls profissionais (Junos/VyOS/OPNsense). |
| **Contagem regressiva do `commit-confirm` com `Timer.periodic`** | Descartada | Viola a guarda automática de zero-polling (`solid_dry_conventions_test.dart`, `AGENTS.md §9`). `AnimationController` / `Ticker` baseado em `confirmDeadline` resolve com precisão e animação fluida na barra de progresso. |
| **Nova 5ª área `ProductArea.firewall`** | Descartada | Viola ADR 017 ("Quatro áreas, nenhuma a mais"). Integrar sob `ProductArea.core` atende perfis "só Rede" e "só Servidores". |

### 10.2 Riscos de UX e Mitigações

- **Sobrecarga visual no mapa em ataques de DDoS/scan**: mitigado pelo teto de 40 fluxos agregados no backend, consolidação de origens por país/ASN ou top-N e pausa com 1 clique (`Espaço`).
- **Confusão entre "Bloqueio rápido (imediato)" e "Rascunho de regras"**: mitigado deixando explícito no botão e no feedback que `quick_block` entra na hora com expiração (e fica listado em *Zonas e objetos → Bloqueios rápidos*), enquanto regras estruturais passam por *Revisar e aplicar*.
- **Mobile em telas pequenas (`360 px`)**: mitigado com `AppTabBar` rolável com setas, modo **Tabela** disponível como padrão opcional em telas estreitas no Tráfego, `showAdaptiveFormSheet` (BottomSheet com `viewInsets` seguro para teclado) e `AdaptiveActionsBar` evitando botões espremidos.
- **Permissão `firewall` ausente no agente parecendo "bug"**: mitigado por estado dedicado `no_permission` com explicação clara da soberania do `AGENT_ALLOW` e `AgentAllowLine` copiável.

---

## 11. Critérios de Aceite e Plano de Testes (Frontend)

Na fase de implementação, o módulo só é considerado pronto com todas as validações de `AGENTS.md §1` passando (`dart format`, `flutter analyze`, `flutter test`, `flutter build web --release --no-web-resources-cdn`) mais os seguintes testes específicos:

1. **Guarda arquitetural (`frontend/test/conventions/solid_dry_conventions_test.dart`)**:
   - Incluir `lib/features/firewall/` em `_forbiddenFeatureTargetsFor` (isolada de `network`, `servers`, `plugins`, `vpn`, `ai`).
   - Garantir zero `Timer.periodic(`, zero `DropdownButtonFormField`, zero `TabBar(`, zero `apiClientProvider` na camada visual, zero `.toStringAsFixed(` e zero `err.toString()`.
2. **Prova de Tempo Real Exclusivo por SSE (`AGENTS.md §9`)**:
   - Teste de provider/widget comprovando que `FirewallTrafficPage` adquire `firewall_traffic` no `initState()`, aplica `firewall:traffic_snapshot` e `firewall:traffic_frame` sem nenhuma chamada HTTP repetida, e libera o interesse no `dispose()`.
3. **Testes Unitários de Layout e Apresentação**:
   - `firewall_traffic_layout_test.dart`: geometria determinística das 4 colunas, agrupamento de bloqueados na barreira da borda e interpolação com `estimatedBytes == true`.
   - `firewall_presentation_test.dart`: geração de frases legíveis em português no Modo Básico e mapeamento de todos os `DriverDiagnosticCode`.
4. **Widget Tests de Segurança, Fluxo e Acessibilidade**:
   - `firewall_commit_confirm_test.dart`: prévia bloqueada quando `blockers` não vazio; banner de contagem regressiva sincronizado por `confirmDeadline`; transição por SSE `firewall:apply_progress` (`confirmed` e `rolled_back`).
   - `firewall_traffic_a11y_test.dart`: com `MediaQueryData(disableAnimations: true)`, o ticker de partículas permanece parado; alternância `Mapa` ↔ `Tabela` preserva filtros e seleção; `Semantics` presentes nos nós e fluxos.
   - `firewall_permissions_test.dart`: renderização correta para `admin`, `operator` e `viewer`, além dos estados `no_permission`, `drift`, `offline` e `openwrt_legacy_fw3`.
