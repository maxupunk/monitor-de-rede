# Decisões de arquitetura (ADR)

Registro das decisões técnicas do backend Rust. Cada arquivo tem contexto,
decisão, **evidência medida** e consequências — incluindo o trabalho extra que a
decisão cria.

| # | Decisão | Spike | Status |
| :-: | :--- | :--- | :--- |
| [001](001-snmp-client.md) | Cliente SNMP: `rasn-snmp` com transporte próprio em `tokio` | SPIKE-01 | aceito |
| [002](002-rustscan-embedding.md) | Port scanner: algoritmo do RustScan, não a crate (licença GPL + API sem streaming) | SPIKE-02 | aceito |
| [003](003-icmp-dgram.md) | ICMP por `SOCK_DGRAM`, sem `CAP_NET_RAW` | SPIKE-03 | aceito |
| [004](004-dns-wire.md) | DNS: `hickory-proto` no formato wire, sem cliente pronto | SPIKE-04 | aceito |
| [007](007-scheduler-processo-unico.md) | Scheduler: laço em processo único; deps de processo em `after_context` | — | aceito (emendado pelo 025) |
| [008](008-syslog-parser.md) | Syslog: `syslog_loose` com resgate do `<pri>` e severidade por tópico | SPIKE-06 | aceito |
| [009](009-device-adapters.md) | Plataformas: registro único com `DeviceAdapter` e adapters especializados | — | aceito |
| [010](010-docker-engine-api.md) | Docker: API nativa pelo socket, com mutações administrativas e auditadas | — | aceito (socket movido pelo 014) |
| [011](011-agente-remoto.md) | Agente remoto: WebSocket de saída sobre a VPN, política local soberana, Docker por fonte injetável; entrega confirmada dos eventos (protocolo 13) | — | aceito |
| [012](012-plugins-de-dispositivo.md) | Plugins de dispositivo: script Rhai em sandbox, E/S por transporte único, aprovação por chamada | — | aceito |
| [013](013-ponte-de-banco-pelo-agente.md) | Backup de banco que só o agente alcança: ponte TCP tipada, dump continua na central | — | aceito |
| [014](014-docker-local-pelo-agente.md) | Docker da central atendido por um agente local: socket fora da API, um caminho só para todo host | — | aceito |
| [015](015-teste-de-enlace.md) | Teste de enlace: motores iperf3/btest nativos, papéis declarados por plugin, orquestração na central | — | aceito |
| [016](016-acesso-dedicado-por-chave.md) | Acesso dedicado por chave SSH: senha do administrador só no primeiro acesso, chave por equipamento, host fixado | — | aceito |
| [017](017-arquitetura-modular.md) | Arquitetura modular: Áreas do produto em runtime (Núcleo, Rede, Servidores, VPN) e reconstrução no lugar em crates | — | aceito e implementado |
| [018](018-loco-ou-axum.md) | Manter o Loco.rs como ponto de montagem, sem trocar por `axum` + `sea-orm` direto | — | aceito |
| [019](019-papel-por-area.md) | Papel por área: operator, viewer ou sem acesso em Rede, Servidores e VPN; admin global vale em tudo | — | aceito |
| [020](020-postgresql-padrao-do-container.md) | PostgreSQL 18 como banco padrão do container (logs em banco separado); SQLite continua alternativa | — | aceito |
| [021](021-deploy-continuo-pelo-agente.md) | Deploy contínuo: GitHub compila, central decide (OIDC, aprovação, janela, rollback), agente aplica numa raiz só | — | aceito |
| [022](022-registry-proprio.md) | Registry próprio: OCI em Rust na central, entrada e entrega pelo canal do agente (envio por OIDC no modo Actions), varredura com OSV local | SPIKE-REG-01..05 | aceito e implementado (fases 0–5) |
| [023](023-compilacao-no-servidor.md) | Compilação no servidor (estilo Dokploy/Coolify): push pelo GitHub App, agente compila em BuildKit dedicado, imagem no registry da central, deploy pela fila do 021 | SPIKE-BLD-01..04 | aceito e implementado |
| [024](024-servidor-mcp-seguro.md) | Servidor MCP seguro: Streamable HTTP nativo em crate dedicado (`crates/mcp`), PAT escopado por projeto, origem interna por padrão e aprovação humana preservada, sem depender da IA local | — | aceito e implementado |
| [025](025-varios-processos-lider-e-notify.md) | Vários processos da central: rotinas de fundo só no líder (`pg_try_advisory_lock` em sessão dedicada) e eventos/snapshots entre processos por `LISTEN`/`NOTIFY` | — | aceito e implementado |
| [026](026-mover-projeto-entre-servidores.md) | Mover ou copiar container/projeto entre servidores: compose reconstruído da Engine, central retransmite (origem → central → destino) com SHA-256, conferência antes, origem guardada antes de removida, protocolo 8 com a permissão `migrate` | — | aceito e implementado |
| [027](027-descoberta-topologia-por-mac-fdb.md) | Descoberta de topologia por MAC/FDB: adapters plugáveis (SNMP BRIDGE/Q-BRIDGE-MIB, OpenWrt e MikroTik SSH via `DeviceTransport`), persistência em `device_fdb_entries`, resolvedor puro borda vs tronco (teorema AFT + menor contagem de MACs) e prioridade `mac_fdb` (80) no `link_resolver` | — | aceito e implementado |
| [028](028-hexagonal-onde-sim-onde-nao.md) | Arquitetura hexagonal onde rende: memória de processo chaveada por id como objeto injetado (`IdKeyedMemory`) num registro com `invalidate` único avisado entre processos (`Notice::MemoryReset`), instante como parâmetro, decisão pura separada da busca; sem repositório por agregado sobre o banco | — | aceito e implementado |
| [029](029-runners-github-pelo-agente.md) | Runners self-hosted do GitHub pelo agente: configuração JIT na central pelo GitHub App (`administration: write`), container efêmero e isolado na rede `netmonitor-runners` por `DockerCall::Runner*` sob permissão `runner` fora do padrão (protocolo 10), salvaguardas em repo público, supervisor no líder e status pelo log via SSE `deploys:runner-pool` | — | aceito |
| [030](030-atualizacao-de-imagens.md) | Atualização de imagens nos servidores Docker: verificação de digest na central (HEAD + cache/governador; registry próprio pelo banco), protocolo 11 (`RegistryAuth` via `X-Registry-Auth`, `revertTo`, `ContainerUpdateOutcome`) sem permissão nova, políticas com label soberana `com.netmonitor.update=disabled`, gatilho OIDC (`/api/deploy-hooks/github/images`) + registry próprio e SSE `docker:updates` | — | aceito |
| [031](031-autoatualizacao-do-agente.md) | Autoatualização do agente recusado por versão: a central grava e mostra a recusa (`probes.refused_protocol`), fecha o WebSocket com o código 4426 (fora do envelope, sem subir o protocolo) e o agente baixa da própria central o binário (`/api/agents/release` com SHA-256), nunca rebaixa e se reexecuta do diretório de estado, sem root | — | aceito e implementado |
| [032](032-limpar-residuo-de-projeto.md) | Limpar o resíduo de um projeto compose: `DockerCall::ProjectPrunePlan`/`ProjectPrune` sob a permissão `cleanup` fora do padrão (protocolo 12); pasta só das labels da Engine, fica o compose, o ambiente, o que é montado e o que o compose cita; prévia com token, nome digitado, sem cópia; auxiliar sem rede com a imagem do ADR 026 | — | aceito e implementado |
| [033](033-atualizacao-do-agente-sob-demanda.md) | Atualização sob demanda do agente pela central: identidade de build (`BUILD_VERSION`/`BUILD_SHA`) em central e agente, quadro `Close` 4427 (sem subir protocolo) com conferência de SHA-256 e proibição de rebaixamento, lote sequencial um a um com confirmação de versão (`POST /api/agents/{id}/update`, `/update-all`, `/update/cancel`) e SSE `agents:update` | — | aceito e implementado |
| [034](034-runners-windows-nativos-e-sob-demanda.md) | Runners Windows nativos pelo agente e escala sob demanda via webhook `workflow_job`: `Command::NativeRunner` desacoplado de `DockerCall` sob permissão `runner_native` fora do padrão (protocolo 14), Windows Job Object + workspace efêmero com junction NTFS + `install.ps1` + autoatualização no Windows, fila FIFO por servidor em `ci_runner_demand` (`m20261226_000001_ci_runner_modes_and_demand`) e trava absoluta para repositórios privados no modo nativo | — | aceito |
| [035](035-conexao-oauth-do-mcp.md) | Conexão por OAuth no servidor MCP, para controlar pelo WhatsApp com o Meta Muse: descoberta, registro e PKCE que terminam num token MCP comum, sem tabela nova | — | aceito e implementado (falta validar com o Muse real) |
