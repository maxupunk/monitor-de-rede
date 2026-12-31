# ADR 036 — Firewall multi-servidor (modelo canônico, drivers Debian/nftables, OpenWrt/fw4 e MikroTik/RouterOS, tráfego ao vivo e detecção de ameaças)

## Status

**Aceito** (2026-12-30; em implementação na branch `dev`, F0–F5 completos e F6
como testes simulados ponta a ponta). Decisões do usuário consolidadas:

1. **Área do produto:** `Area::Core` (sem 5ª área);
2. **Controle de acesso:** toda mutação (inclusive `quick_block`) exige `admin`
   (`Role::can_manage_firewall`); `operator` fica restrito a simulação/dry-run e
   triagem de alertas;
3. **GeoIP e reputação:** base **DB-IP Lite** e feeds públicos básicos
   **ligados por padrão** (sincronização no líder, anti-SSRF, *fail-open*
   offline, atribuição CC BY 4.0 na interface e chave para desligar);
4. **NetFlow/IPFIX:** incluído nesta entrega, após a coleta básica da F3;
5. **Mobile (`< 600 px`):** aba Tráfego abre em **Tabela** por padrão (com
   botão para alternar para o Mapa).

Acompanha os documentos especializados em `docs/firewall/`:

- [drivers.md](../firewall/drivers.md) — tradução canônica → `nftables`, OpenWrt `fw4`/`uci` e MikroTik RouterOS, importação, convivência e drift;
- [monitoramento_trafego.md](../firewall/monitoramento_trafego.md) — coleta compartilhada de fluxos/contadores/logs, agregação e contrato SSE da animação;
- [deteccao_ameacas.md](../firewall/deteccao_ameacas.md) — detectores de ataques/anomalias, integração ao motor de alertas e bloqueio de 1 clique;
- [ux.md](../firewall/ux.md) — navegação, mapa animado de tráfego, modo básico/avançado, fluxo anti-lockout e acessibilidade.

Estende os ADRs [008](008-syslog-parser.md) (syslog), [009](009-device-adapters.md)
(adapters por plataforma), [011](011-agente-remoto.md) (agente só de saída,
política local soberana, enum fechado), [012](012-plugins-de-dispositivo.md)
(transporte único `DeviceTransport`), [016](016-acesso-dedicado-por-chave.md)
(chave SSH dedicada com TOFU), [017](017-arquitetura-modular.md) (arquitetura
modular e 4 áreas fixas), [019](019-papel-por-area.md) (papéis e acesso),
[025](025-varios-processos-lider-e-notify.md) (rotinas só no líder e
`LISTEN`/`NOTIFY`), [028](028-hexagonal-onde-sim-onde-nao.md) (`IdKeyedMemory`,
`now` por parâmetro e decisão pura) e [031](031-autoatualizacao-do-agente.md)
(autoatualização do agente via `Close` 4426). `PROTOCOL_VERSION` 14 → **15**.

---

## Contexto

O NetMonitor já observa equipamentos de rede (ICMP, SNMP, Syslog, FDB/topologia,
Wi-Fi, enlaces), opera túneis WireGuard e gerencia hosts Linux/Docker via
`netmonitor-agent`. Nos três ambientes dominantes da frota — **servidores
Debian/Linux** (com `nftables`, frequentemente coexistindo com Docker e
WireGuard), **roteadores OpenWrt** (com `fw4`/`uci` sobre `nftables`) e
**roteadores MikroTik (RouterOS)** (com `/ip/firewall`, `/ipv6/firewall`,
`address-list` e `/interface/list`) — o gerenciamento de firewall hoje é manual
e fragmentado: o usuário precisa abrir SSH ou Winbox em cada equipamento, lidar
com sintaxes distintas (`nft` vs. `uci`/`fw4` vs. RouterOS), sem visão
consolidada de tráfego em tempo real, sem histórico/rollback anti-lockout e sem
resposta rápida a varreduras ou ataques.

Hoje o repositório já traz peças isoladas relacionadas a OpenWrt, MikroTik e
firewall que devem ser **reaproveitadas** e nunca duplicadas (AGENTS.md §11):

- `backend/crates/vpn/src/profiles/openwrt.rs` e `mikrotik.rs` — geram comandos
  `uci` (OpenWrt) e scripts RouterOS idempotentes com `escape_uci`,
  `escape_routeros`, remoção por comentário e ordenação no topo (`move ...
  destination=0`);
- `frontend/lib/features/vpn/widgets/vpn_firewall_hints_dialog.dart` — apenas
  exibe texto para copiar/colar quando o túnel bloqueia ICMP;
- `backend/crates/network/src/plugins/dedicated_access/openwrt.rs` e
  `mikrotik.rs` — provisionam chave SSH `ed25519` dedicada com `PinnedHostKey`
  (TOFU, ADR 016): no OpenWrt via Dropbear e no RouterOS ≥ 7.12 criando o
  usuário/grupo `netmonitor` com `policy="ssh,read,write,test,policy,sensitive"`;
- `backend/crates/network/src/topology/fdb/openwrt_adapter.rs` e
  `mikrotik_adapter.rs` — exemplos prontos de adapters Rust nativos sobre
  `DeviceTransport` (sem script Rhai), incluindo parser `print terse
  without-paging` (`split_terse_tokens`) para RouterOS 6 e 7 e suporte a
  `LocalTransport`, `AgentTransport` (`Command::DeviceIo`) e `FakeTransport`;
- `backend/crates/network/src/plugins/builtin/mikrotik-routeros.nmplugin.json` —
  evidências e comandos de diagnóstico RouterOS já validados em equipamento real;
- `backend/crates/core/src/shared/cidr.rs` — parsing e validação de IPv4/IPv6 e
  CIDR;
- `backend/crates/core/src/shared/ssh.rs` — `PinnedHostKey` e autenticação por
  chave `russh`;
- `backend/crates/core/src/events/{bus,interest,audience}.rs` — barramento SSE
  global, fan-out `LISTEN`/`NOTIFY` e `Interests` por tela aberta;
- `backend/crates/core/src/alerts/contracts.rs` — `AlertDataset` / `AlertTarget`
  para entregar fatos ao motor de alertas existente sem duplicar regras,
  silenciamento, histerese ou canais de notificação.

O objetivo de produto é entregar uma experiência unificada de **Firewall
multi-servidor** com quatro pilares:

1. **Monitoramento animado de tráfego** — visualização clara e fluida mostrando
   por onde o tráfego entra, passa e sai (Internet → Borda → Zonas → Hosts),
   aceito vs. bloqueado, com filtros, pausa e clique para inspecionar;
2. **Visão geral + Modo básico** — saúde da frota, política padrão, assistentes
   guiados ("Liberar porta", "Bloquear IP/país", "Redirecionar porta", modelos
   prontos);
3. **Modo avançado** — zonas, interfaces, grupos de endereços/serviços, tabela
   ordenável de regras filter/NAT, visualização do ruleset compilado (`nft` /
   `uci batch`) e diff linha a linha por alvo;
4. **Alertas de tráfego anômalo e ataques** — port scan, força bruta, flood,
   desvio de baseline, drift externo e resposta em 1 clique com expiração.

Tudo preservando rigidamente as fronteiras do sistema (`AGENTS.md` §3, §7, §9,
§10–§13): API sem privilégio nem shell/CLI `nft`, agente remoto só de saída com
enum fechado e permissão fora do padrão, tempo real exclusivamente via SSE
global (zero polling), paridade PostgreSQL 18 + SQLite e separação modular por
crates.

---

## Decisão

### 1. Organização modular: crate novo `crates/firewall` e Área `Core` (ADR 017/019)

#### Crate dedicado `backend/crates/firewall` (`netmonitor-firewall`)

Criamos o crate **`backend/crates/firewall`**, seguindo o mesmo padrão de
`crates/mcp` e `crates/vpn`:

- **Dependências permitidas no workspace:** exclusivamente `netmonitor-core` e
  `netmonitor-agent-protocol`. Registrado em `PERMITIDAS` em
  `backend/tests/conventions/architecture.rs` como
  `("firewall", &["core", "agent-protocol"])`.
- **Nenhuma dependência de `network`, `servers`, `vpn`, `nucleo` ou
  `assistant`.**
- **Estrutura de módulos do crate `backend/crates/firewall/src/`:**
  ```text
  backend/crates/firewall/src/
  ├── lib.rs              ponto de entrada: rotas, rotinas, retenção, IA, handler do agente
  ├── central.rs          trait CentralServices + wrapper Central (no shared_store)
  ├── model/              CanonicalRuleset, zonas, grupos, regras, NAT, ManagementGuard (ts-rs)
  ├── driver/             porta hexagonal FirewallDriver, DriverCapabilities, ApplyPlan, ObservedState
  ├── drivers/
  │   ├── nftables/       compilador puro, parser nft -j, importação e cliente via AgentHub
  │   ├── openwrt_fw4/    compilador puro uci batch, parser uci -X, importação e cliente via DeviceAccess
  │   └── mikrotik_routeros/ compilador puro RouterOS, parser terse/export, importação e cliente via DeviceAccess
  ├── agent/              AgentCommandHandler no binário netmonitor-agent (nft sem shell, watchdog local, sampler)
  ├── services/           targets, revisions, planner, apply_flow (commit-confirm), quick_blocks, drift, memory (IdKeyedMemory)
  ├── traffic/            coletor compartilhado (Interests), agregador, geoip.rs (MMDB opcional), SyslogObserver
  ├── detection/          detectores de ameaças (8 regras), AlertDataset, supressões e feeds de reputação
  ├── ai_tools/           ferramentas do ToolGroup::Firewall (Passive, Active e DeviceAccess confirmado)
  ├── controllers/        rotas /api/firewall/* (apenas extrai, valida, delega, serializa)
  ├── views/              DTOs camelCase de resposta e payloads SSE
  └── migrations/         migrations PG 18 + SQLite das 10 tabelas próprias
  ```
- **Integração pelo ponto de montagem (`backend/src/registries.rs` e
  `backend/src/app.rs`):**
  - `CentralServices` próprio de `crates/firewall` (mesmo padrão de
    `VpnCentral` / `ServersCentral` / `NetworkCentral`) fornece avaliação de
    alertas (`alert_manager::evaluate`), encerramento de escopo, envio de
    notificações, consulta de logs/baseline de syslog e resolução de dispositivos;
  - `DeviceIoClient` (ou método `exec_ssh` no trait existente
    `netmonitor_core::devices::access::DeviceAccess`) é implementado por
    `crates/network` sobre `DeviceTransport` (`LocalTransport` / `AgentTransport`
    via `Command::DeviceIo`) e injetado pelo ponto de montagem — assim o driver
    OpenWrt usa toda a infraestrutura de credencial dedicada/TOFU (ADR 016) sem
    `crates/firewall` depender de `crates/network`;
  - `netmonitor_core::syslog::SyslogObserver` (novo ponto de extensão no `core`,
    instalado no `shared_store` pelo ponto de montagem) é chamado como hook O(1)
    na ingestão em `crates/nucleo/src/services/syslog/ingest.rs`, permitindo que
    `crates/firewall` receba em tempo real logs de drop (`NM_FW:<rule8>:<verdict> `)
    e falhas de autenticação SSH/admin sem `crates/nucleo` depender de
    `crates/firewall`;
  - No binário do agente (`backend/src/bin/agent.rs`), `crates/firewall::agent`
    contribui um `AgentCommandHandler` (ADR 017) para `Command::Firewall` e
    `Command::SetFirewallLive`.

```mermaid
graph LR
    app["backend (montagem + binário agente)"] --> fw["crates/firewall"]
    app --> core["crates/core"]
    app --> net["crates/network"]
    app --> srv["crates/servers"]
    app --> nuc["crates/nucleo"]
    fw --> core
    fw --> proto["crates/agent-protocol"]
    core --> proto
    net -. "implementa DeviceAccess::exec_ssh" .-> core
    nuc -. "implementa FirewallCentral" .-> fw
```

**Por que crate dedicado e não dentro de `crates/network` ou `crates/servers`?**

- Firewall atua nos **dois mundos**: roteadores OpenWrt (infraestrutura de rede)
  e servidores Debian/Linux (hosts com `netmonitor-agent`). Colocá-lo em
  `network` acoplaria usuários de servidores Linux a todo o subsistema de Rede;
  colocá-lo em `servers` deixaria roteadores OpenWrt fora de lugar; colocá-lo em
  `nucleo` inflaria o crate central com compiladores `nftables`/`uci`, coletor
  de fluxos e detectores de ameaças.
- Um crate dedicado preserva compilação incremental rápida (ADR 017) e garante
  no compilador que o domínio de firewall converse com o resto apenas por
  contratos do `core`.

#### Área de produto: `Area::Core` (sem criar 5ª área)

O ADR 017 e o `AGENTS.md` §13 fixam **quatro áreas, nenhuma a mais** (`Core`,
`Network`, `Servers`, `Vpn`). O Firewall entra em **`Area::Core`** — exatamente
como `Dispositivos` (`/devices`), `Servidores remotos` (`/remote-servers`),
`Logs` (`/logs`) e `Alertas` (`/alerts`) — porque protege tanto instalações
"só Servidores" quanto "só Rede".

- **Não é toggle de controle de acesso:** quem autoriza é o papel (seção 8).
- **Revelação progressiva:** sem alvos configurados, a tela `/firewall` mostra
  estado vazio orientado a ação (conectar servidor Debian com permissão
  `firewall` ou vincular roteador OpenWrt com acesso dedicado), e o coletor de
  tráfego só roda quando há alvos ativos **e** assinantes na tela.
- **Alternativa registrada para validação do usuário:** caso o dono do produto
  prefira que o item Firewall no menu possa ser ocultado junto da área **Rede**
  (com RBAC por área `Network` do ADR 019), a troca é declarativa (mover o
  registro de rotas/prefixos `/api/firewall`, `firewall:` e `ProductArea` de
  `Core` para `Network`), sem mudar o crate `crates/firewall`.

---

### 2. Transporte por alvo e preservação das fronteiras (`AGENTS.md` §7)

```mermaid
flowchart TB
    API["Central API (usuário app, CapEff = 0)\ncrates/firewall"]

    subgraph Debian["Alvo Debian/Linux (DriverKind::DebianNftables)"]
        Hub["AgentHub (WebSocket saída-only)"]
        Ag["netmonitor-agent\nAGENT_ALLOW inclui 'firewall' (fora do padrão)\nCAP_NET_ADMIN / tabela inet netmonitor_fw"]
        Nft["Kernel netfilter / nftables\n(nft sem shell, conntrack)"]
        API --> Hub
        Ag -. "WSS de saída (ADR 011)" .-> Hub
        Ag --> Nft
    end

    subgraph OpenWrt["Alvo OpenWrt (DriverKind::OpenwrtFw4)"]
        DA["DeviceAccess::exec_ssh (trait no core)"]
        DT["DeviceTransport (crates/network)\nLocalTransport ou AgentTransport (DeviceIo)"]
        OW["Roteador OpenWrt (Dropbear SSH)\nChave dedicada ed25519 + TOFU (ADR 016)\nuci batch + fw4 check/reload"]
        API --> DA --> DT --> OW
    end

    subgraph Mikrotik["Alvo MikroTik (DriverKind::MikrotikRouterOs)"]
        MK["Roteador MikroTik (RouterOS SSH)\nUsuário netmonitor + chave ed25519 + TOFU (ADR 016)\n/ip/firewall + /interface/list + /system/scheduler"]
        DT --> MK
    end
```

#### A. Debian / Linux — `Command::Firewall` no `netmonitor-agent` (Protocolo 15)

A API **nunca** abre SSH para o servidor Debian e **nunca** executa `nft` ou
comandos privilegiados. Todo controle passa pelo `netmonitor-agent` já existente
(ADR 011):

- **`PROTOCOL_VERSION` sobe de 14 → 15** em
  `backend/crates/agent-protocol/src/protocol.rs` (handshake estrito; agentes em
  v14 recebem `Close 4426` e se autoatualizam pela central conforme ADR 031).
- **Duas permissões novas, ambas estritamente fora de `Policy::default()`** em
  `backend/crates/agent-protocol/src/policy.rs` (e fora do padrão do agente
  local; a política local `AGENT_ALLOW` no host permanece soberana):
  - **`Permission::FirewallRead` (`"firewall_read"`):** libera exclusivamente
    operações de leitura e telemetria (`ProbeEnvironment`, `Inspect`, `DryRun`,
    `ReadCounters` e `Command::SetFirewallLive`). Permite que o operador
    habilite monitoramento de tráfego animado, detecção de drift e alertas em um
    servidor Debian **sem** conceder à central poder para modificar o ruleset;
  - **`Permission::Firewall` (`"firewall"`):** libera mutações (`Apply`,
    `Confirm`, `Rollback`, `QuickBlock`). Em `Policy::from_permissions`, conceder
    `Permission::Firewall` implica automaticamente `Permission::FirewallRead`.
- **Novas variantes fechadas no enum `Command`** em
  `backend/crates/agent-protocol/src/protocol.rs` (nunca shell, caminho
  arbitrário nem comando livre):
  - **`Command::SetFirewallLive { interval_ms: u64 }`** (`firewall_read`):
    liga (`> 0`) ou desliga (`0`) o envio efêmero de quadros de tráfego ao vivo
    (`AgentEvent::FirewallTrafficLive` via `Body::Event`), análogo ao
    `Command::SetLive` do Docker (`agents/background.rs`). Os rollups
    periódicos de 1 minuto (para detecção 24/7 e histórico) seguem pelo caminho
    confirmado `AgentEvent::FirewallTrafficRollup` via `Body::Delivery` (ADR 011
    protocolo 13);
  - **`Command::Firewall { call: FirewallCall }`**, com `FirewallCall` fechado:
    - `ProbeEnvironment` (`firewall_read`) — detecta `nft`, versão,
      `CAP_NET_ADMIN`, `conntrack`, `nf_conntrack_acct`, presença de
      `ufw`/`firewalld`/`iptables-nft`/Docker/WireGuard e interfaces de rede;
    - `Inspect` (`firewall_read`) — executa `nft -j list ruleset` (invocando
      `Command::new("nft")` diretamente, **sem shell**) + tabela de
      interfaces/rotas + contadores da tabela `inet netmonitor_fw`;
    - `DryRun { ruleset_nft, base_hash }` (`firewall_read`) — grava em arquivo
      temporário dentro do diretório de estado do agente (`<state>/firewall/`) e
      valida com `nft -c -f <arquivo>`;
    - `Apply { transaction_id, ruleset_nft, base_hash, confirm_timeout_secs }`
      (`firewall`) — confere `base_hash`, valida invariantes locais de segurança,
      salva snapshot da tabela atual em `<state>/firewall/backup-<tx>.nft`,
      aplica `nft -f` atomicamente e arma o watchdog **local no agente** quando
      `confirm_timeout_secs` está presente;
    - `Confirm { transaction_id }` (`firewall`) — desarma o watchdog e, se
      persistência em disco estiver habilitada no host, grava o fragmento
      gerenciado em caminho fixo controlado (`/etc/nftables.d/netmonitor.nft`,
      fora de entrada do usuário);
    - `Rollback { transaction_id }` (`firewall`) — restaura o snapshot da
      transação imediatamente e desarma o watchdog;
    - `QuickBlock { family, direction: QuickBlockDirection, element, timeout_secs, action: Add | Remove }`
      (`firewall`) — `QuickBlockDirection` é um enum fechado (`Ingress | Egress`);
      a central **nunca** envia nome de set arbitrário. O próprio agente mapeia
      `(family, direction)` aos sets fixos gerenciados em `inet netmonitor_fw`
      (`nm_quick_block_in_v4`, `nm_quick_block_in_v6`, `nm_quick_block_out_v4`,
      `nm_quick_block_out_v6`) e executa `nft add/delete element` O(1);
    - `ReadCounters` (`firewall_read`) — lê contadores de regras/sets da tabela
      `inet netmonitor_fw` para telemetria e agregação.
- **Defesa em profundidade no agente (§7):** antes de chamar `nft -f`, o próprio
  agente faz validação estrutural por blocos/chaves do script recebido e
  **recusa** qualquer comando fora do namespace exclusivo **`inet netmonitor_fw`**
  (somente `table inet netmonitor_fw {}`, `flush table inet netmonitor_fw` e
  `table inet netmonitor_fw { ... }` no topo; recusa `flush ruleset` global,
  `delete table`, `include`, `define`/`redefine` e remoção da cadeia de guarda
  de gerência). Isso protege cadeias do Docker (`DOCKER`, `DOCKER-USER`) e do
  WireGuard mesmo em caso de comprometimento da central.
- **Agente em container vs. namespace de rede do host (§7 / §3):** no
  `docker-compose.yml` publicado da central, o serviço local `netmonitor-agent`
  roda em bridge netns **sem** `network_mode: host` e **sem** `CAP_NET_ADMIN` —
  e o compose publicado **não** deve receber essas elevações por padrão. Para
  gerenciar o firewall `nftables` de um servidor Debian/Linux, o caminho
  recomendado é o binário nativo `netmonitor-agent` via **systemd** com
  privilégio mínimo (`AmbientCapabilities=CAP_NET_ADMIN`, sem `root` pleno), ou
  um container opt-in explícito com `network_mode: host` + `CAP_NET_ADMIN`.
  `ProbeEnvironment` verifica ambos e bloqueia automaticamente um agente
  `in_container` em netns isolado (`agent_isolated_netns` /
  `agent_missing_cap_net_admin`), impedindo que o sistema altere por engano o
  netns interno de um container em vez do host real.

#### B. OpenWrt — `DeviceAccess` / `DeviceTransport` com chave SSH dedicada (ADR 016)

Roteadores OpenWrt têm flash/RAM limitados e não executam o binário Rust
`netmonitor-agent`. Por isso o transporte reaproveita a infraestrutura já
auditada do sistema:

- **Canal e fronteira (`DeviceAccess::exec_ssh`):** nova operação unitária no
  trait `netmonitor_core::devices::access::DeviceAccess`, delegando ao
  `DeviceTransport` de `crates/network`, que roteia transparentemente via
  `LocalTransport` (SSH direto pela central ou VPN) ou `AgentTransport`
  (`Command::DeviceIo`, permissão `device_io` já existente no agente do site).
  **Fronteira estrita (ADR 012/016):** `exec_ssh` recebe sempre `device_id: i64`
  (nunca host/IP livre), e separa chamadas **interativas** (aceitam
  `SecretStorage::Key` ou sessão `SecretStorage::Ask`, devolvendo
  `AppError::MissingCredential` 409 quando ausente) de **rotinas 24/7 em
  segundo plano** (drift, expiração, coleta), que exigem exclusivamente
  `SecretStorage::Key`.
- **Credencial:** chave SSH `ed25519` dedicada no Dropbear com `PinnedHostKey`
  (TOFU, ADR 016). A senha do root nunca é armazenada no banco.
- **Driver nativo em Rust (não script Rhai):** embora use o mesmo
  `DeviceTransport`, o compilador `OpenwrtFw4Driver` vive em código Rust tipado
  em `crates/firewall/src/drivers/openwrt_fw4/`, testado com `FakeTransport` e
  snapshots `insta` (mesmo padrão do `OpenwrtSshFdbAdapter`, ADR 027). Toda
  entrada interpolada em `uci` passa por sanitização estrita (`escape_uci`
  promovido para `netmonitor_core::shared` para DRY com `crates/vpn`).

#### C. MikroTik (RouterOS) — `DeviceAccess` / `DeviceTransport` com chave SSH dedicada (ADR 016)

Roteadores MikroTik também não executam `netmonitor-agent` e já possuem acesso
dedicado testado em produção ([ADR 016](016-acesso-dedicado-por-chave.md),
`backend/crates/network/src/plugins/dedicated_access/mikrotik.rs`):

- **Canal escolhido:** o mesmo `DeviceAccess::exec_ssh` sobre `DeviceTransport`
  (`LocalTransport` direto pela central/VPN ou `AgentTransport` via
  `Command::DeviceIo` com `device_io` quando o roteador estiver atrás de um
  agente remoto), sem abrir nenhuma porta adicional no roteador e sem alterar o
  `agent-protocol` para MikroTik.
- **Credencial e privilégios mínimos (ADR 016):** no RouterOS ≥ 7.12, o usuário
  dedicado `netmonitor` já é provisionado com chave `ed25519` + `PinnedHostKey`
  (TOFU) no grupo `netmonitor` com `policy="ssh,read,write,test,policy,sensitive"`
  — ficando de fora `winbox`, `web`, `api`, `rest-api`, `ftp`, `telnet`,
  `password` e `reboot`. Essa política **já cobre integralmente** `/ip/firewall/*`,
  `/ipv6/firewall/*`, `/interface/list/*`, `/ip/traffic-flow` e `/system/scheduler`
  (usado para o watchdog local de `commit-confirm`). Nenhuma senha de
  equipamento é gravada no banco (preservando a regra 9 do ADR 016). RouterOS
  6.x (que não aceita chave `ed25519`) permanece utilizável sob demanda com a
  credencial de sessão `ask` (30 min em memória), sinalizado pelo diagnóstico
  `routeros_legacy_v6_limited`.
- **Escopo gerenciado por marcação (`nm:`):** o driver Rust nativo
  (`crates/firewall/src/drivers/mikrotik_routeros/`, testado com `FakeTransport`
  e snapshots `insta`) só altera ou remove regras e listas marcadas com o
  prefixo **`nm:`** no `comment` (reaproveitando o idioma de
  `crates/vpn/src/profiles/mikrotik.rs` e promovendo `escape_routeros` para
  `netmonitor_core::shared`), preservando regras criadas manualmente no Winbox.
  O parsing da leitura reaproveita a estratégia `print terse without-paging` de
  `crates/network/src/topology/fdb/mikrotik_adapter.rs`.
- **Por que não REST API (`/rest` v7) ou API binária (8728/8729) na v1?** Ver
  [Alternativas descartadas](#alternativas-descartadas): ambas exigem Basic Auth
  / usuário+senha a cada conexão (sem suporte a chave SSH nem token de longa
  duração), violando a eliminação de senhas no banco do ADR 016 e exigindo abrir
  serviços adicionais (`www-ssl`/`api-ssl`) no roteador.

---

### 3. Modelo Canônico de Regras (`crates/firewall/src/model/`)

O usuário edita **um único modelo declarativo** (`CanonicalRuleset`), armazenado
como JSON versionado por alvo e tipado em Rust com `#[serde(rename_all = "camelCase")]`
e `#[derive(TS)]` (`ts-rs`). Os três drivers (`DebianNftables`, `OpenwrtFw4` e
`MikrotikRouterOs`) traduzem esse modelo para `nftables`, `uci`/`fw4` ou script
RouterOS e reportam explicitamente qualquer lacuna por `DriverCapabilities` e
`DriverDiagnostic`.

```rust
pub struct CanonicalRuleset {
    pub schema_version: u16,                    // 1
    pub defaults: DefaultPolicies,
    pub zones: Vec<FirewallZone>,
    pub zone_forwardings: Vec<ZoneForwarding>,
    pub address_groups: Vec<AddressGroup>,
    pub service_groups: Vec<ServiceGroup>,
    pub rules: Vec<FirewallRule>,               // ordenadas por `priority` crescente
    pub nat_rules: Vec<NatRule>,
    pub management_guard: ManagementGuard,      // anti-lockout obrigatório
}
```

#### Entidades do modelo canônico

| Peça | Campos principais (`camelCase`) | Papel nos drivers e na UI |
| :--- | :--- | :--- |
| **`DefaultPolicies`** | `input`, `output`, `forward` (`accept \| drop \| reject`), `synFloodProtection`, `dropInvalid`, `allowEstablishedRelated` (padrão `true`), `allowLoopback` (padrão `true`), `ipv6Enabled` | Mapeia para `config defaults` no `fw4` e políticas base das cadeias em `inet netmonitor_fw`. |
| **`FirewallZone`** | `id` (slug), `name`, `interfaces: Vec<String>` (kernel/RouterOS: `eth0`, `ether1`, `wg0`), `logicalNetworks: Vec<String>` (UCI OpenWrt: `lan`, `wan`, `wg_nm`; ou nome de `/interface/list` existente no MikroTik), `subnets: Vec<String>`, `input`, `output`, `forward`, `masquerade`, `mssClamping`, `role` (`wan \| lan \| vpn \| dmz \| management \| container \| custom`) | `role` organiza automaticamente o grafo animado de tráfego (Internet → Borda/WAN → Zonas → Hosts). No `fw4`, `logicalNetworks` vira `list network` e `interfaces` avulsas viram `list device`; no RouterOS, vira `/interface/list` (`nm-zone-<id>` ou lista existente). |
| **`ZoneForwarding`** | `id`, `srcZone`, `destZone`, `enabled`, `family` (`any \| ipv4 \| ipv6`) | Permite encaminhamento entre zonas (ex.: `lan → wan`, `vpn → lan`). No RouterOS vira regra `chain=forward` usando `in-interface-list` e `out-interface-list`. |
| **`AddressGroup`** | `id`, `name`, `description?`, `entries: Vec<AddressEntry>` (`ip`, `cidr`, `range`, `mac`, `country` ISO-3166 alpha-2), `isDynamicBlocklist: bool` | Compilado para `set` em `nftables`, `config ipset` no `fw4` e `/ip/firewall/address-list` + `/ipv6/firewall/address-list` no RouterOS (`list=nm-grp-<slug>`). Grupos mistos IPv4+IPv6 são desdobrados deterministicamente por família nos três drivers. |
| **`ServiceGroup`** | `id`, `name`, `description?`, `entries: Vec<ServiceEntry>` (`protocol`: `tcp \| udp \| tcp_udp \| icmp \| icmpv6 \| any`, `ports: Vec<PortSpec>` single/range, `icmpTypes: Vec<String>`) | Reutilizável em várias regras (DRY). `icmpTypes` preserva regras nativas do OpenWrt (`Allow-Ping`, `Allow-ICMPv6-*`) e do RouterOS na importação sem perda. |
| **`FirewallRule`** | `id: Uuid`, `name`, `description?`, `enabled`, `priority: i32`, `direction` (`input \| output \| forward`), `family`, `srcZone?`, `destZone?`, `src: AddressMatch` (`any \| inline \| groupRef`, `negate: bool`), `dest: AddressMatch`, `service: ServiceMatch` (`negate: bool`), `action` (`accept \| drop \| reject { with? }`), `rateLimit?` (`count`, `per`, `burst?`), `log` (`enabled`, `prefix?`, `rateLimitPerMin?`), `schedule?` (dias/horário), `expiresAt?`, `origin` (`manual \| wizard \| threat_response \| imported \| system_guard`), `counterEnabled` (padrão `true`) | `id: Uuid` viaja como comentário (`comment "nm:<uuid>"` no `nftables` e `comment="nm:<uuid>"` no RouterOS; seção `nm_r_<rule8>` + `option name 'nm:<rule8> ...'` no `fw4`) para casar contadores → `ruleId`; regras com `log.enabled` emitem prefixo padronizado `NM_FW:<rule8>:<verdict> ` (com `limit rate` obrigatório contra log flood) nos três drivers para correlacionar drops no syslog. Regras com `expiresAt <= now` são omitidas na compilação e limpas por rotina periódica. |
| **`NatRule`** | `id: Uuid`, `name`, `enabled`, `priority: i32`, `kind`: `PortForward { srcZone, proto, externalPort, internalIp, internalPort?, destZone?, srcDip?, reflection, allowedSrc }` \| `Masquerade { outZone, src }` \| `Snat { outZone, src, toIp }`, `log`, `counterEnabled` | Cobre encaminhamento de portas (DNAT + hairpin/reflection), mascaramento de saída e SNAT explícito (`/ip/firewall/nat` `dstnat`/`srcnat` no RouterOS). |
| **`ManagementGuard`** | `enabled` (padrão `true`), `preserveSshPorts: Vec<u16>`, `preserveManagementCidrs: Vec<String>`, `preserveAgentEgress: bool`, `preserveEstablished: bool` | Compilado em `priority = -1000` (acima de qualquer regra do usuário). Garante acesso SSH/gerência, IP da central, túnel WireGuard (`10.8.0.0/24`) e saída do agente. |

---

### 4. Porta Hexagonal `FirewallDriver` (`crates/firewall/src/driver/`)

Seguindo o [ADR 028](028-hexagonal-onde-sim-onde-nao.md), a lógica de tradução,
importação e validação é **100% pura** (recebendo `now: DateTime<Utc>` como
parâmetro — sem `Utc::now()` interno, sem E/S, testável com snapshots `insta`),
enquanto a E/S remota fica isolada nos métodos assíncronos do adaptador:

```rust
#[async_trait]
pub trait FirewallDriver: Send + Sync {
    fn kind(&self) -> DriverKind;
    fn capabilities(&self) -> DriverCapabilities;

    /// Compilação, validação anti-lockout e cálculo de diff 100% puros.
    fn compile(
        &self,
        desired: &CanonicalRuleset,
        ctx: &CompileContext, // inclui `now: DateTime<Utc>`, `observed`, `target_meta`
    ) -> AppResult<ApplyPlan>;

    /// Interpreta snapshot bruto (`nft -j` ou `uci -X show`) em estado observado.
    fn parse_observed(&self, raw: &RawObservedSnapshot) -> AppResult<ObservedState>;

    /// Converte estado observado em rascunho canônico + relatório de perdas/avisos.
    fn import_ruleset(
        &self,
        observed: &ObservedState,
        options: &ImportOptions,
    ) -> AppResult<ImportReport>;

    /// Coleta o snapshot bruto do alvo (`nft -j`, `uci -X show` ou `print terse`);
    /// o serviço em seguida chama `parse_observed(&raw)` para obter `ObservedState`
    /// (`state_hash`, contadores, `exposed_wan_ports` e `drift_diff`).
    async fn inspect(&self, target: &TargetHandle) -> AppResult<RawObservedSnapshot>;

    /// Validação remota sem aplicar (`nft -c -f`, `fw4 check` + `fw4 print`,
    /// ou validação estática + conferência de interfaces/listas no RouterOS).
    async fn dry_run(&self, target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult>;

    /// Aplica atomicamente; em `CommitConfirm`, arma watchdog local no alvo.
    /// `ApplyReceipt` devolve `transactionId`, `revisionId`, `appliedAt`,
    /// `confirmDeadline`, `remainingSecs`, `serverNow` (imune a clock skew) e
    /// `autoRollbackArmed`.
    async fn apply(
        &self,
        target: &TargetHandle,
        plan: &ApplyPlan,
        mode: ApplyMode, // CommitConfirm { timeout_secs } | Immediate
    ) -> AppResult<ApplyReceipt>;

    /// Confirma a transação pendente, desarmando o rollback automático local.
    async fn confirm(
        &self,
        target: &TargetHandle,
        transaction_id: Uuid,
    ) -> AppResult<ConfirmReceipt>;

    /// Reverte imediatamente para o snapshot anterior da transação.
    async fn rollback(
        &self,
        target: &TargetHandle,
        transaction_id: Uuid,
    ) -> AppResult<RollbackReceipt>;

    /// Bloqueio / desbloqueio O(1) de IP/CIDR com TTL nos sets dinâmicos gerenciados.
    /// A camada de serviço aplica trava anti-lockout obrigatória (422 se o CIDR
    /// colidir com `managementGuard`, IP da central, VPN ou `shared::client_addr`).
    async fn quick_block(
        &self,
        target: &TargetHandle,
        entry: &QuickBlockEntry,
    ) -> AppResult<QuickBlockReceipt>;

    async fn quick_unblock(
        &self,
        target: &TargetHandle,
        reference: &QuickBlockRef,
    ) -> AppResult<()>;
}
```

#### Capacidades e diagnósticos tipados (`DriverCapabilities` e `DriverDiagnosticCode`)

O frontend **nunca** faz `if (driver == 'openwrt_fw4')` para esconder campos ou
mostrar avisos (ADR 009 / DRY): ele lê `capabilities` do alvo e os códigos
tipados de `warnings[]`/`blockers[]` do `ApplyPlan`:

- **`DriverCapabilities` (contrato único via `ts-rs`, consumido pela UI sem `if (driver == ...)`):**
  `supportsIpv6`, `supportsZones`, `supportsLogicalNetworks` (`true` no OpenWrt
  UCI), `supportsNatPortForward`, `supportsNatReflection`,
  `supportsSnatMasquerade`, `supportsRateLimit`, `supportsSchedule`,
  `supportsScheduleCustomTz`, `supportsMacMatch`, `supportsGeoipCountry`
  (expansão via MMDB central), `supportsDynamicQuickBlock` (O(1) com TTL nos 3
  alvos), `supportsCommitConfirm`, `supportsDryRunNative` (`true` em
  Debian/OpenWrt; `false` no RouterOS), `supportsAtomicCommit` (`true` em
  Debian/OpenWrt; `false` no RouterOS), `supportsPartialManagedScope` (`true`
  nos 3: `inet netmonitor_fw` / `nm_*` / `comment="nm:"`),
  `supportsRuleCounters`, `supportsConntrackStream`,
  `supportsCoexistenceModes` (`true` no Debian: `ObserveOnly` /
  `CoexistIsolatedTable` / `TakeoverAfterImport`), `supportsTrafficFlowExport`
  (`true` no RouterOS `/ip/traffic-flow`) e `artifactFormat`.
- **`DriverDiagnosticCode` (enum fechado, `snake_case`):**
  `agent_isolated_netns` (*blocker*), `agent_missing_cap_net_admin` (*blocker*),
  `coexistence_manager_active` (`ufw`/`firewalld`),
  `coexistence_iptables_legacy_active`, `coexistence_docker_detected`,
  `openwrt_legacy_fw3` (*blocker* — apenas `fw4` sobre `nftables` é suportado na
  v1), `openwrt_uncommitted_uci_changes` (*blocker*),
  `openwrt_redirect_missing_dest_zone` (*blocker*),
  `openwrt_zone_interface_unresolved`, `openwrt_established_always_on`,
  `openwrt_loopback_always_on`, `routeros_dry_run_static_only`,
  `routeros_non_atomic_apply`, `routeros_legacy_v6_limited`,
  `routeros_fasttrack_detected`, `routeros_ipv6_disabled`,
  `mikrotik_unmanaged_rules_present`, `unsupported_geoip_database` (*blocker*),
  `ipset_entry_limit_exceeded`, `unsupported_mac_in_output` (*blocker*),
  `unsupported_schedule_timezone`, `unsupported_fqdn_static_only`,
  `ipset_mixed_family_split`, `service_group_expanded`,
  `nat_reflection_emulated`, `management_guard_injected`,
  `management_guard_violation` (*blocker*), `rule_expired_omitted` e
  `drift_detected`.
- **`RenderedArtifact`:** `{ format: "nftables" | "uci_batch" | "nftables_compiled" | "routeros_script", filename, content, unifiedDiff? }` —
  permite exibir o ruleset final e o diff linha a linha na aba avançada (inclusive
  o `fw4 print` compilado no dry-run do OpenWrt e o script `.rsc` no MikroTik).

Os detalhes de tradução campo a campo, convivência com Docker/`ufw`/`firewalld`,
importação e snapshots `insta` estão especificados em
[`docs/firewall/drivers.md`](../firewall/drivers.md).

---

### 5. Aplicação segura anti-lockout (5 camadas de proteção)

Errar uma regra de firewall pode derrubar a conexão SSH, o túnel WireGuard ou o
WebSocket do `netmonitor-agent`, isolando um servidor remoto em outra cidade. O
sistema impõe **cinco barreiras encadeadas**:

```mermaid
sequenceDiagram
    actor Admin
    participant UI as Frontend Flutter
    participant API as Central (crates/firewall)
    participant Target as Alvo (Agente Debian ou OpenWrt)

    Admin->>UI: Edita regras (Básico ou Avançado)
    UI->>API: POST /api/firewall/targets/{id}/plan
    API->>API: compile() puro + valida ManagementGuard + gera diff
    API->>Target: dry_run (nft -c -f / fw4 check)
    Target-->>API: DryRunResult (ok + warnings + fw4 print)
    API-->>UI: ApplyPlan (diff estrutural + código gerado + avisos)

    Admin->>UI: Clica "Aplicar com confirmação (60s)"
    UI->>API: POST /api/firewall/targets/{id}/apply (baseStateHash, timeoutSecs=60)
    API->>Target: apply(tx_id, ruleset, baseStateHash, timeout=60s)
    Note over Target: Confere baseStateHash, salva backup local, aplica atomicamente e arma watchdog de 60s
    Target-->>API: ApplyReceipt (confirmDeadline)
    API-->>UI: SSE firewall:apply_progress (contagem regressiva)

    alt Admin confirma dentro do prazo
        Admin->>UI: Clica "Confirmar alterações"
        UI->>API: POST /api/firewall/targets/{id}/confirm (tx_id)
        API->>Target: confirm(tx_id)
        Note over Target: Desarma watchdog e persiste em disco
        Target-->>API: OK
        API-->>UI: SSE firewall:target_updated (status=synced)
    else Conectividade cai ou prazo expira
        Note over Target: Watchdog local expira sem depender da central e restaura backup atomicamente
        Target-->>API: Reconecta / próximo inspect detecta rollback
        API-->>UI: SSE firewall:target_updated (status=rolled_back)
    end
```

1. **Camada 1 — `ManagementGuard` obrigatório (`priority = -1000`):** compilado
   automaticamente antes de qualquer regra de usuário; bloqueia na validação
   pura qualquer alteração que corte SSH cadastrado, IP/sub-rede de gerência,
   túnel WireGuard ou egresso do agente. Desligar o guard exige confirmação
   explícita digitando o nome do alvo e fica destacado como aviso crítico.
2. **Camada 2 — Dry-run obrigatório:** todo plano passa por `nft -c -f`
   (Debian) ou `fw4 check` (OpenWrt) antes de o botão "Aplicar" ser habilitado;
   no MikroTik (`supportsDryRunNative = false`), o dry-run executa validação
   estática da sintaxe RouterOS + verificação remota das interfaces/listas/IPv6
   referenciados e avisa (`routeros_dry_run_static_only`), mantendo
   `commit-confirm` obrigatório.
3. **Camada 3 — Trava otimista de drift (`baseStateHash`):** o `apply` carrega o
   hash do estado observado no plano; se alguém editou o firewall fora do
   NetMonitor no intervalo, o alvo recusa a aplicação (`409 Conflict`) até o
   operador inspecionar e resolver o drift.
4. **Camada 4 — Aplicação atômica / ordenada e isolada:** no Debian, `nft -f`
   troca a tabela dedicada `inet netmonitor_fw` numa transação única do kernel
   (sem janela desprotegida e sem tocar em Docker/WG); no OpenWrt, `uci batch` +
   `fw4 check` + `fw4 reload` após backup de `/etc/config/firewall`; no MikroTik
   (`supportsAtomicCommit = false`), o driver posiciona primeiro o
   `ManagementGuard` no topo (`place-before` / `move destination=0`), aplica
   somente itens marcados `nm:` e nunca toca em regras externas do Winbox. Nos
   três alvos, os bloqueios rápidos (`nm_quick_block_*` / `nm-quick-block`) são
   avaliados **após** o `ManagementGuard`, além de validados na central (422).
5. **Camada 5 — `CommitConfirm` com watchdog local no alvo:** padrão em toda
   aplicação (prazo configurável de 30 s a 300 s, padrão **60 s**). O
   temporizador roda **no próprio alvo** — task no `netmonitor-agent` (Debian),
   processo desanexado no OpenWrt ou agendamento em `/system/scheduler`
   (MikroTik, que restaura o snapshot das regras `nm:` gravado antes do apply e
   se auto-remove; opcionalmente combinado ao Safe Mode em sessão SSH) — nunca
   apenas na central: se a nova regra cortar a rede entre central e alvo, o
   próprio alvo reverte sozinho ao fim da contagem. Na central, o supervisor no
   líder ([ADR 025](025-varios-processos-lider-e-notify.md)) reconcilia
   transações vencidas após `confirmDeadline + 10 s`, re-inspeciona o alvo e
   publica `firewall:target_updated`.

---

### 6. Persistência, Versionamento, Memória e Auditoria (PostgreSQL 18 + SQLite)

Todas as tabelas novas pertencem a `crates/firewall/src/migrations/`
(`mAAAAMMDD_NNNNNN_*`, **nunca** editando migrations publicadas — AGENTS.md §3),
compatíveis com PostgreSQL 18 e SQLite, com FKs apontando apenas para tabelas do
`core` (`sites`, `devices`, `probes`, `users`, `alert_events`) ou internas do
próprio `firewall` (`tests/conventions/architecture.rs`). Toda transação de
escrita usa `netmonitor_core::shared::transaction::begin_write`.

| Tabela | Responsabilidade | Retenção / Backup |
| :--- | :--- | :--- |
| **`firewall_targets`** | Alvos gerenciados (`id`, `name`, `target_kind` [`linux_agent \| openwrt_device \| mikrotik_device`], `driver_kind` [`debian_nftables \| openwrt_fw4 \| mikrotik_routeros`], `probe_id` FK `probes` com índice único explícito `ux_firewall_targets_probe_id`, `device_id` FK `devices` com índice único explícito `ux_firewall_targets_device_id` — ambos sem `NULLS NOT DISTINCT` para paridade PG 18 + SQLite —, `site_id` FK `sites`, `enabled`, `management_guard_json`, `desired_revision_id`, `applied_revision_id`, `pending_revision_id`, `observed_state_hash`, `drift_status`, `last_inspected_at`, `pending_tx_id`, `pending_confirm_deadline`, `capabilities_json`, `unmanaged_warning_json`, `created_at`, `updated_at`). **Sem FK circular:** `desired_revision_id`, `applied_revision_id` e `pending_revision_id` são `BIGINT` anuláveis **sem FK de banco** (integridade garantida pelo serviço; a FK com `ON DELETE CASCADE` existe apenas em `firewall_revisions.target_id`), preservando ordem linear em `CREATION_ORDER` e no backup/restore. Invariante no serviço: `linux_agent` exige `probe_id`; `openwrt_device` e `mikrotik_device` exigem `device_id`. | Entra no backup de configuração (ADR 017/arquitetura §8). |
| **`firewall_revisions`** | Histórico imutável de versões canônicas por alvo (`id`, `target_id` FK `firewall_targets` `ON DELETE CASCADE`, `version` único por alvo em `ux_firewall_revisions_target_version`, `status` [`draft \| pending_confirm \| applied \| rolled_back \| superseded \| failed`], `canonical_json`, `canonical_hash`, `rendered_artifacts_json`, `diff_summary_json`, `change_note`, `created_by` FK `users`, `applied_by` FK `users`, `applied_at`, `confirmed_at`, `rolled_back_at`, `created_at`). Permite restaurar qualquer versão anterior com um novo `plan` + `commit-confirm`. | Entra no backup de configuração; retenção configurável das versões `draft`/`superseded` antigas (mantendo sempre a ativa + últimas N aplicadas). |
| **`firewall_quick_blocks`** | Bloqueios rápidos com expiração (`id`, `target_id` FK `firewall_targets` `ON DELETE CASCADE`, `cidr`, `family`, `direction` [`ingress \| egress`], `reason`, `source_alert_id` FK `alert_events` anulável, `expires_at`, `status` [`applying \| active \| revoked \| expired \| failed`], `created_by` FK `users`, `created_at`, `revoked_at`, `revoked_by` FK `users`). | Entra no backup de configuração; rotina no líder expira/revoga bloqueios vencidos (`RetentionJob` para histórico encerrado > 90 d). |
| **`firewall_known_services`** | Inventário de portas/serviços legitimamente expostos em `wan` por alvo (para o detector `new_exposed_service` em `deteccao_ameacas.md`). | Entra no backup de configuração. |
| **`firewall_threat_suppressions`** | Supressões/exceções explícitas de alertas de ameaça por `(target_id, threat_kind, ip/cidr)` com validade opcional (`deteccao_ameacas.md`). | Entra no backup de configuração. |
| **`firewall_traffic_1m`** / **`firewall_rule_hits_1m`** | Rollups append-only por minuto de tráfego por alvo/zona/veredito e contadores delta por regra (`monitoramento_trafego.md`), sem `updated_at`. | Fora do backup de configuração; retenção `RETENTION_FIREWALL_TRAFFIC_DAYS=14` via `RetentionJob`. |
| **`firewall_traffic_hourly`** | Rollup horário consolidado a partir de `firewall_traffic_1m` (análogo a `monitor_results_hourly`), reutilizado pela baseline horária de detecção (DRY). | Fora do backup de configuração; retenção configurável (mínimo 31 d). |
| **`firewall_reputation_feeds`** / **`firewall_reputation_entries`** | Feeds públicos básicos de reputação de IP/CIDR (`deteccao_ameacas.md`), **ligados por padrão** (sync no líder, anti-SSRF, *fail-open*, chave para desligar), análogo a `oui_vendors` e `registry_advisories`. | Fora do backup (dado público rebaixável). |

- **Estado em memória (`ADR 028`):** nenhum estado chaveado por `target_id` em
  `static`. O crate registra um único objeto composto **`FirewallMemory`**
  (implementando `netmonitor_core::memory::IdKeyedMemory`, no mesmo molde de
  `AlertMemory`) no `shared_store` via `registries::install_id_keyed_memories`,
  agregando os subcomponentes `FirewallTrafficMemory` (cache de últimos
  contadores, anéis Top-N e streams ativos), `ThreatDetectionMemory` (janelas
  deslizantes dos detectores) e `DriftCooldown`. Ao restaurar backup ou zerar o
  banco, `IdKeyedMemories::invalidate` zera todos eles em todos os processos via
  `Notice::MemoryReset`. Quando o líder sincroniza feeds de reputação, anuncia
  **`Notice::ReputationReloaded`** (ADR 025) para que os demais processos
  recarreguem o `ReputationIndex` em memória; e quando qualquer instância da
  central tem assinante com `?interest=firewall_traffic`, anuncia
  **`Notice::InterestActive`** (TTL 15 s) para que apenas o líder execute o
  coletor SSH compartilhado (`remote_poller.rs`) sem duplicar chamadas a
  roteadores OpenWrt/MikroTik.
- **Trilha de auditoria:** `ResourceType` em `crates/core/src/audit.rs` ganha
  `FirewallTarget`, `FirewallRevision` e `FirewallQuickBlock`. Toda mutação
  (criar/remover alvo, editar rascunho, aplicar, confirmar, reverter,
  quick-block, importar estado, desligar `ManagementGuard`) grava linha em
  `audit_logs` com usuário, IP, alvo, versão e resumo do diff.
- **Rotinas no líder (ADR 025):** `crates/firewall` registra `Routine` e
  `RetentionJob` em `AreaRoutines`:
  1. reconciliação de `pending_confirm_deadline` vencidos;
  2. expiração de `firewall_quick_blocks` e regras com `expiresAt <= now`;
  3. verificação periódica de drift (`inspect` espaçado por alvo, respeitando
     cooldown sem sobrecarregar roteadores OpenWrt);
  4. purga de rollups de tráfego e revisões antigas (`RetentionJob`).

---

### 7. API HTTP e Tempo Real exclusivamente por SSE (`AGENTS.md` §9)

#### Rotas HTTP (`/api/firewall/*`)

Prefixo sob o guarda JWT global (`controllers/auth_guard.rs`), DTOs estritamente
em `camelCase`, erros `{"message": "..."}` em português e paginação `{data, meta}`:

```text
GET|POST         /api/firewall/targets                           lista (snapshot/busca) e cadastro de alvo
GET|PUT|DELETE   /api/firewall/targets/{id}                      detalhe, metadados/guard e remoção
POST             /api/firewall/targets/{id}/probe                verifica prontidão/capacidades e coexistência
POST             /api/firewall/targets/{id}/inspect              lê estado vivo do alvo (atualiza drift)
POST             /api/firewall/targets/{id}/import               importa estado observado como rascunho canônico

GET              /api/firewall/targets/{id}/revisions            histórico paginado de revisões
GET              /api/firewall/targets/{id}/revisions/{revId}    detalhe + canonicalJson + renderedArtifacts
POST             /api/firewall/targets/{id}/draft                salva rascunho canônico (ou cria a partir de versão anterior)
POST             /api/firewall/targets/{id}/plan                 compila diff + executa dry-run remoto
POST             /api/firewall/targets/{id}/apply                aplica revisão (CommitConfirm por padrão)
POST             /api/firewall/targets/{id}/confirm              confirma transação pendente (desarma rollback)
POST             /api/firewall/targets/{id}/rollback             reverte imediatamente transação pendente

GET|POST         /api/firewall/targets/{id}/quick-blocks             lista bloqueios rápidos ativos/histórico e aplica 1-clique
DELETE           /api/firewall/targets/{id}/quick-blocks/{blockId}   revoga bloqueio rápido (quick_unblock)

GET              /api/firewall/presets                           modelos prontos do modo básico (Web, SSH restrito, WireGuard...)
GET              /api/firewall/targets/{id}/traffic/history      histórico não-live (`1m|1h`, consultado sob demanda por janela)
GET              /api/firewall/targets/{id}/traffic/top          ranking sob demanda (`by=talkers|ports|blocked|rules`)
GET              /api/firewall/targets/{id}/traffic/connections  conexões completas paginadas sob demanda (`?page=&limit=&zone=&verdict=&ip=&port=`)
GET              /api/firewall/targets/{id}/traffic/rule-hits    acertos por regra (`days=14`) e detecção de regras mortas

GET|POST         /api/firewall/targets/{id}/known-services       inventário de portas expostas aprovadas/ignoradas em `wan`
POST             /api/firewall/targets/{id}/known-services/approve  aprova serviço recém-exposto a partir do alerta
GET|POST         /api/firewall/suppressions                      supressões anti-falso positivo (globais ou por alvo)
DELETE           /api/firewall/suppressions/{id}                 remove supressão
GET|POST         /api/firewall/reputation-feeds                  catálogo e ativação de feeds opcionais de reputação
PUT|DELETE       /api/firewall/reputation-feeds/{id}             altera ou remove feed customizado
POST             /api/firewall/reputation-feeds/{id}/sync        força sincronização sob demanda do feed (admin)
```

#### Contrato de resumo do alvo (`FirewallTargetSummary`)

Para que a UI diferencie claramente *"o agente só liberou `firewall_read`"* de
*"o usuário logado é `viewer`/`operator`"*, cada item de `GET /api/firewall/targets`
e `firewall:snapshot` expõe explicitamente:

- `id`, `name`, `targetKind` (`linux_agent | openwrt_device | mikrotik_device`),
  `driverKind` (`debian_nftables | openwrt_fw4 | mikrotik_routeros`), `probeId?`,
  `deviceId?`, `siteId?`;
- `status` (`synced | drift | pending_confirm | applying | error | offline | no_permission | unmanaged`);
- `agentPermission` (`"none" | "read" | "write"` — para alvos `linux_agent`;
  `"write"` para alvos SSH com credencial válida e `"none"` quando ausente) e
  `canApply: bool` (interseção da permissão do alvo com `Role::can_manage_firewall`
  do usuário da sessão);
- `capabilities: DriverCapabilities`, `managementGuardEnabled: bool`,
  `activeRevisionVersion?`, `pendingTx?` (`{ transactionId, revisionId, appliedAt, confirmDeadline, remainingSecs, serverNow }`),
  `unmanagedWarning?`, `activeBlocksCount`, `openThreatsCount`.

#### Eventos SSE no stream global `GET /api/events/stream` (zero polling)

Nenhum endpoint SSE paralelo e nenhum temporizador/polling no frontend:

- **Interesse por tela aberta:** nova constante `FIREWALL_TRAFFIC = "firewall_traffic"`
  em `netmonitor_core::events::interest::KNOWN` (`GET /api/events/stream?interest=firewall_traffic`).
  O coletor compartilhado de tráfego na central (no líder) **só ativa** coleta
  nos alvos quando `Interests::is_watched("firewall_traffic")` é verdadeiro,
  distribuindo a mesma amostra para todas as abas abertas. Um receptor UDP
  opcional de NetFlow v5/v9/IPFIX para Traffic Flow do MikroTik (porta > 1024 na
  central, desligado por padrão — análogo ao receptor syslog, sem privilégio e
  sem jamais abrir porta no `netmonitor-agent`) é detalhado em
  `docs/firewall/monitoramento_trafego.md`.
- **Eventos de domínio e snapshots (prefixo `firewall:`):**
  - `firewall:snapshot` (snapshot no `EventBus::publish_snapshot`, entregue logo
    após `stream:connected`): lista resumida de `FirewallTargetSummary` com
    saúde, drift, pendências de `commit-confirm`, contagem de bloqueios e
    ameaças abertas;
  - `firewall:target_updated` (durável): mudança de estado, drift, revisão
    aplicada/confirmada/revertida ou bloqueio rápido alterado;
  - `firewall:apply_progress` (snapshot efêmero por `targetId`): etapas do
    `apply` (`validating` → `backing_up` → `applying` → `pending_confirm` →
    `confirmed` / `rolled_back`) com `confirmDeadline`, `remainingSecs` e
    `serverNow` para a contagem regressiva na UI ficar imune a *clock skew* no
    navegador/Android;
  - `firewall:traffic_snapshot` (snapshot no `EventBus::publish_snapshot`, chave
    `firewall-traffic-<targetId>`, entregue logo após `stream:connected` quando
    o interesse `firewall_traffic` está ativo): nós, top-40 fluxos, `overflow`,
    `sampleIntervalMs`, capacidades de telemetria e série inicial dos últimos 30
    pontos;
  - `firewall:traffic_frame` (efêmero via `publish_ephemeral`, `< 6 KiB` para
    viajar direto no `pg_notify` do ADR 025 sem gravar em `event_outbox`):
    quadro agregado a cada 2 s (Debian) ou 5 s (OpenWrt e MikroTik) com
    `sampleIntervalMs`, `natTarget?`, nós, top-40 fluxos, `overflow` e 1 novo
    ponto da série (detalhado em `docs/firewall/monitoramento_trafego.md`);
  - `firewall:threat_detected` (efêmero, apenas para destaque visual imediato no
    mapa animado e feed da tela de Firewall). A persistência, o ciclo de vida
    (`active`/`acknowledged`/`silenced`/`resolved`) e as notificações vivem
    **exclusivamente** em `alert_events` via `AlertDataset`
    (`eventType: "firewall_threat"`, `AlertCategory::Firewall`,
    `catalog::once::ensure_firewall_defaults`, detalhado em
    `docs/firewall/deteccao_ameacas.md` — DRY absoluto).

---

### 8. Controle de Acesso e Papéis (ADR 019)

Seguindo a mesma régua de segurança já adotada para Docker (`can_manage_docker`)
e Plugins (`can_manage_plugins`) em `backend/crates/core/src/roles.rs`,
introduzimos **`Role::can_manage_firewall`** (somente `Role::Admin`):

| Ação | `Viewer` | `Operator` | `Admin` |
| :--- | :---: | :---: | :---: |
| Ver visão geral, mapa animado de tráfego, regras, histórico de revisões e alertas | ✅ | ✅ | ✅ |
| Reconhecer/silenciar alertas de ameaça (motor de alertas existente) | ❌ | ✅ | ✅ |
| Simular alterações (criar prévia/diff `dry-run` sem aplicar nem sobrescrever estado) | ❌ | ✅ | ✅ |
| Cadastrar/remover alvos, editar regras/zonas/objetos, importar estado, **aplicar/confirmar/reverter** e **bloquear/desbloquear IP (1 clique)** | ❌ | ❌ (`403`) | ✅ |
| Desabilitar `ManagementGuard` (com confirmação por nome digitado) | ❌ | ❌ (`403`) | ✅ |

Justificativa: uma única regra incorreta pode indisponibilizar acesso remoto a
servidores ou abrir serviços internos à internet; exigir `admin` para mutações
efetivas no firewall mantém coerência com Docker e Plugins no ADR 019. A rota
fica coberta pelo teste automático `backend/tests/requests/route_access.rs`.

---

### 9. Integração com o Assistente IA e MCP

Novo grupo sob demanda **`ToolGroup::Firewall`** em
`backend/crates/core/src/ai/tools.rs` (não ocupa tokens no contexto quando a
pergunta não trata de firewall):

| Ferramenta | `ToolKind` | `admin_only` | `external_text` | `McpExposure` | O que faz |
| :--- | :--- | :---: | :---: | :--- | :--- |
| `get_firewall_overview` | `Passive` | `false` | `false` | `ByKind` (leitura) | Lista alvos, status, políticas padrão, drift, bloqueios ativos e pendências. |
| `get_firewall_rules` | `Passive` | `false` | **`true`** | `ByKind` (leitura) | Consulta zonas, grupos, regras filter/NAT e revisão ativa de um alvo (contém nomes/comentários vindos do alvo). |
| `get_firewall_traffic_summary` | `Passive` | `false` | **`true`** | `ByKind` (leitura) | Resume top talkers, fluxos bloqueados recentes e alertas de ameaça (contém `asnOrg`/nomes externos). |
| `get_firewall_threats` | `Passive` | `false` | **`true`** | `ByKind` (leitura) | Lista ameaças ativas/recentes, bloqueios rápidos ativos e supressões (contém evidências/trechos de log). |
| `get_firewall_hourly_pattern` | `Passive` | `false` | `false` | `ByKind` (leitura) | Perfil horário por `(dia útil/fim de semana, hora)` de `firewall_traffic_hourly` com gráfico `AiChart` (irmã de `get_hourly_pattern`). |
| `plan_firewall_change` | `Active` | `false` | **`true`** | `Hidden` | Monta um rascunho de alteração (ex.: liberar porta, bloquear CIDR) e executa `dry-run`, devolvendo diff e avisos **sem aplicar** no alvo. |
| `apply_firewall_quick_block` | `DeviceAccess` | `true` | `false` | `Hidden` | Aplica bloqueio pontual de IP/CIDR com TTL obrigatório (padrão 1 h, máx. 24 h via IA). **Sempre pede confirmação humana a cada chamada**, nunca agendável (`schedulable = false`), e recusa bloquear IPs de gerência/central/VPN. |

**Limite de segurança para a IA (mesma filosofia do ADR 026):** a IA **não**
possui ferramenta para aplicar um ruleset inteiro, alterar `ManagementGuard` ou
remover alvo. Para mudanças estruturais, ela gera um rascunho validado
(`plan_firewall_change`) e direciona o administrador para revisar o diff e
executar o `commit-confirm` na interface.

---

## Alternativas descartadas

| Alternativa | Por que foi descartada |
| :--- | :--- |
| **API executar `nft` ou abrir SSH direto sem `DeviceTransport`/agente** | Viola frontalmente o `AGENTS.md` §7: o processo da API roda sem capabilities (`CapEff = 0`) e nunca executa comandos privilegiados no host. |
| **Gerenciar servidores Debian por SSH na central (como o OpenWrt)** | Inverte a fronteira do [ADR 011](011-agente-remoto.md): exigiria porta SSH acessível e credenciais root de cada servidor guardadas na central, além de impedir stream de contadores/conntrack com baixa latência pelo túnel existente. |
| **Gerenciar MikroTik via API REST (`/rest` v7) ou API binária (8728/8729) na v1** | Ambas exigem usuário e senha a cada conexão (Basic Auth / login sem suporte a chave SSH ou token duradouro), violando o [ADR 016](016-acesso-dedicado-por-chave.md) (que eliminou senhas de equipamento no banco em `m20261028_000001`), exigiriam habilitar serviços/portas extras (`www-ssl`/`api-ssl`) e impediriam rotinas 24/7 sem guardar senha. A chave SSH `ed25519` dedicada com TOFU (`DeviceTransport`) já funciona em produção para o usuário `netmonitor`. |
| **Usar scripts Rhai (plugins) como motor principal do firewall OpenWrt ou MikroTik** | Compilação de regras, anti-lockout, diff estrutural, `commit-confirm` e importação exigem tipagem estrita, invariantes verificadas em compilação e testes unitários/snapshots `insta` determinísticos; drivers Rust nativos sobre `DeviceTransport` (ADR 027) oferecem isso mantendo toda a segurança de credenciais e TOFU do ADR 016. |
| **Substituir o ruleset inteiro do host Debian (`flush ruleset`)** | Destruiria cadeias gerenciadas por Docker (`DOCKER`, `DOCKER-USER`), WireGuard, Podman ou políticas locais do host. Isolar o NetMonitor na tabela dedicada `inet netmonitor_fw` (com prioridade explícita e validação no agente) elimina esse risco. |
| **Criar uma 5ª área de produto (`Area::Firewall`)** | Quebra o invariante do [ADR 017](017-arquitetura-modular.md) e `AGENTS.md` §13 ("Quatro áreas, nenhuma a mais"), multiplicando matriz de papéis, onboarding e toggles. |
| **Rollback temporizado controlado apenas pela central** | Se a nova regra derrubar a conexão entre a central e o servidor/roteador, a central nunca conseguiria enviar o comando de rollback. O temporizador precisa rodar **localmente no alvo**. |
| **Polling HTTP no frontend para mapa de tráfego ou contagem do `commit-confirm`** | Proibido pelo `AGENTS.md` §9; substituído pelo stream SSE global com `Interests::FIREWALL_TRAFFIC` e coletor compartilhado no backend. |
| **Suportar `iptables-legacy` e OpenWrt `fw3` na v1** | Duplica a superfície de compiladores e bugs para backends em fim de vida (Debian 10+ usa `nftables` por padrão; OpenWrt 22.03+ usa `fw4`). A v1 detecta e sinaliza claramente (`openwrt_legacy_fw3` / `coexistence_manager_active`) em vez de gerar regras frágeis; adapters adicionais podem ser plugados na mesma trait `FirewallDriver` no futuro (OCP). |

---

## Riscos e mitigações

| Risco | Mitigação |
| :--- | :--- |
| **Lockout do administrador ou queda do agente após `apply`** | Defesa em 5 camadas: `ManagementGuard` (`priority = -1000`), `dry-run` remoto, `baseStateHash`, aplicação atômica e `commit-confirm` com watchdog local no alvo. |
| **Conflito com Docker, WireGuard, `ufw` ou `firewalld` no Debian** | Tabela isolada `inet netmonitor_fw` (nunca `flush ruleset` global); `ProbeEnvironment` detecta gestores ativos e exibe diagnóstico claro (`coexistence_manager_active` / `coexistence_docker_detected`) antes de aplicar. |
| **Aplicação não atômica e regra `fasttrack-connection` no MikroTik** | `ManagementGuard` sempre posicionado no topo (`place-before` / `move destination=0`); gerenciamento restrito à tag `nm:`; watchdog local via `/system/scheduler` reverte automaticamente se a confirmação não chegar; detecção de FastTrack emite `routeros_fasttrack_detected` avisando sobre contorno de contadores/regras abaixo dele. |
| **Drift (edição manual por SSH, LuCI ou Winbox fora do NetMonitor)** | `baseStateHash` trava sobrescrita silenciosa; rotina periódica detecta divergência e publica `drift_detected` + alerta opcional (`docs/firewall/deteccao_ameacas.md`). |
| **Sobrecarga de CPU/rede em roteadores OpenWrt pequenos durante monitoramento de tráfego** | Coleta ativa **apenas** com `Interests::is_watched("firewall_traffic")`, intervalos adaptativos e fontes leves detalhadas em `docs/firewall/monitoramento_trafego.md`. |
| **Crescimento de tabela de eventos/histórico** | `firewall:traffic_frame` é efêmero (`publish_ephemeral`, fora de `event_outbox`); rollups e revisões antigas têm `RetentionJob` registrado em `AreaRoutines`. |
| **Incompatibilidade de versão de protocolo com agentes em campo** | `PROTOCOL_VERSION` 14 → 15 com `Close 4426` e autoatualização automática pela central (ADR 031). |

---

## Consequências

### Positivas

- Experiência única para servidores Debian (`nftables`), roteadores OpenWrt
  (`fw4`/`uci`) e roteadores MikroTik (`RouterOS`) sob o mesmo modelo canônico,
  com extensibilidade limpa via trait `FirewallDriver` (futuros drivers:
  OPNsense, FreeBSD `pf`).
- Zero violação das fronteiras do sistema: API continua sem privilégio, agente
  continua só de saída com permissões `firewall_read`/`firewall` fora do padrão,
  OpenWrt e MikroTik usam chave dedicada com TOFU, tempo real 100% SSE.
- Segurança operacional de nível produção desde o primeiro dia: dry-run, diff
  legível, `ManagementGuard` e `commit-confirm` com rollback autônomo no alvo.
- Reaproveitamento máximo (DRY): `AlertDataset`, `EventBus`/`Interests`,
  `DeviceTransport`/`PinnedHostKey`, `IdKeyedMemory`, `AreaRoutines`,
  `audit_logs`, `shared::cidr`, `escape_uci`, `escape_routeros`, parser `terse`
  e `AiToolHandler`.

### Custos e trabalho extra

- Incremento do protocolo do agente para **v15** (`PROTOCOL_VERSION = 15`) e
  duas novas permissões fora do padrão (`Permission::FirewallRead` e
  `Permission::Firewall`, com opção no instalador e no `AgentPolicyPicker`).
- Novo crate `backend/crates/firewall`, nova entrada em `PERMITIDAS`
  (`tests/conventions/architecture.rs`), 10 novas tabelas em migrations
  PG+SQLite e atualização de `CREATION_ORDER` (`crates/core/src/models/tables.rs`)
  e catálogo de backup.
- Extensões pontuais no `core`: `DeviceAccess::exec_ssh` (por `device_id`,
  separando interativo de 24/7), `SyslogObserver`, `Role::can_manage_firewall`,
  `ResourceType::Firewall*`, `ToolGroup::Firewall`,
  `Interests::FIREWALL_TRAFFIC`, `AlertCategory::Firewall`,
  `Notice::InterestActive`, `Notice::ReputationReloaded` e promoção de
  `escape_uci`, `escape_routeros` e `split_terse_tokens` para
  `netmonitor_core::shared`.
- Implementação coordenada das fases descritas no
  [roadmap](../roadmap.md) e consolidadas em [`docs/firewall/README.md`](../firewall/README.md).
