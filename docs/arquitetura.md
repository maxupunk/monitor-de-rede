# Arquitetura

Descreve o sistema **como ele é hoje**. Quando este documento e o código
divergirem, o código está certo e este arquivo está desatualizado.

O backend é **Rust sobre [Loco.rs](https://loco.rs/)**, em `backend/`. As
decisões técnicas vigentes estão em [`adr/`](adr/).

---

## 1. O que o sistema faz

Atende dois públicos na mesma instalação:

- **Rede** — descobre dispositivos, executa checagens de disponibilidade (ICMP,
  HTTP, TCP, DNS, SNMP), coleta métricas, monta topologia, mede enlaces e Wi-Fi
  e, opcionalmente, sobe um servidor WireGuard para alcançar redes remotas.
- **Servidores** — gerencia hosts e containers Docker por agentes
  ([ADR 011](adr/011-agente-remoto.md), [ADR 014](adr/014-docker-local-pelo-agente.md)),
  faz backup de bancos ([ADR 013](adr/013-ponte-de-banco-pelo-agente.md)),
  conduz o deploy contínuo das stacks compose a partir do GitHub
  ([ADR 021](adr/021-deploy-continuo-pelo-agente.md)), provisiona runners
  self-hosted do GitHub Actions ([ADR 029](adr/029-runners-github-pelo-agente.md)),
  verifica e aplica atualizações de imagens Docker manual ou automaticamente
  pelo CI ([ADR 030](adr/030-atualizacao-de-imagens.md)) e move ou copia um
  container ou um projeto inteiro de um servidor para outro
  ([ADR 026](adr/026-mover-projeto-entre-servidores.md)).

Os dois compartilham alertas, notificações, eventos, Assistente IA e a SPA, que
recebe tudo em tempo real por SSE. Cada instalação liga só as **áreas do
produto** que usa (Rede, Servidores, VPN; o Núcleo sempre) — ver
[§11-F](#11-f-áreas-do-produto) e o [ADR 017](adr/017-arquitetura-modular.md).

## 2. Stack

| Camada | Tecnologia |
| :--- | :--- |
| API, scheduler, probe | Rust — [Loco.rs](https://loco.rs/) sobre `axum` e `tokio` |
| ORM e migrations | SeaORM + `sea-orm-migration` |
| Banco | PostgreSQL 18 no compose (serviço `postgres`, [ADR 020](adr/020-postgresql-padrao-do-container.md)); PostgreSQL também no desenvolvimento (`docker-compose.dev.yml`); SQLite só na suíte de testes — o boot o recusa fora dela |
| Autenticação | JWT (`loco_rs::auth`), HS512 |
| Tempo real | SSE |
| Frontend | Vue 3 + TypeScript + Vite + Vuetify + Pinia + PWA, servido pela própria API |
| Túnel | WireGuard (`wireguard-tools` no mesmo container, com fallback em userspace via `wireguard-go` quando o kernel não traz o módulo) |
| Implantação | Docker Compose — a aplicação e o agente local do Docker ([ADR 014](adr/014-docker-local-pelo-agente.md)) |

Não há Redis, nem fila externa, nem broker. Ver [§12](#12-o-que-não-existe).

## 3. Topologia de processos

**Um container.** Dentro dele, dois processos e uma divisão de privilégio:

| Processo | Usuário | Papel |
| :--- | :--- | :--- |
| `backend-cli start` | `app` | API HTTP na 3333, SPA na mesma porta, barramento SSE e o ciclo de monitores. Sem capability alguma. |
| `wireguard-watcher.sh` | `root` | Aplica `wg0.conf` com `wg syncconf` (só peers mudaram) ou recria a `wg0` (mudou a seção `[Interface]`), escolhe no boot o backend do `iptables` (`nft` ou `legacy`) e publica `wg0.status`. Derruba a `wg0` no `SIGTERM`. É quem usa o `NET_ADMIN`. |

```text
┌──────────────────────────── container netmonitor ────────────────────────────┐
│                                                                              │
│   :3333 ──▶ SPA (/app/web)  ─┐                                               │
│             API (/api/*)    ─┤  backend-cli start   (usuário `app`)     │
│             SSE             ─┤    └─ ciclo de monitores a cada 5 s           │
│                              │    └─ escuta LISTEN/NOTIFY (ADR 025)          │
│                              └────────────┬──────────────┐                   │
│                                           │ wg0.conf     │ TCP 5432          │
│                                           ▼              ▼                   │
│                              wireguard-watcher.sh    serviço `postgres`      │
│                              (root, NET_ADMIN)                               │
│                                     │  ▲                                     │
│                                     ▼  │ wg0.status                          │
│   :51820/udp ◀────────────────── wg0 ──┘                                     │
└──────────────────────────────────────────────────────────────────────────────┘
```

Eram oito serviços. O que aconteceu com cada um:

| Serviço | Para onde foi |
| :--- | :--- |
| `migration` | `auto_migrate` no boot do servidor. `create_app` migra, `run_task` não — um probe remoto continua sem tocar no esquema. |
| `scheduler` | Laço in-process (`initializers::monitoring`). O [ADR 007](adr/007-scheduler-processo-unico.md) exige um processo longevo, não um container próprio — e no mesmo processo os eventos do ciclo nascem onde estão as conexões SSE. |
| `probe` (LAN) | Redundante: enxergava exatamente a mesma rede que o servidor. Monitores sem `probe_id` rodam no próprio servidor. |
| `vpn-probe` | A `wg0` passou a ser do próprio processo. Não é mais registrado no boot, e os monitores da VPN rodam locais. |
| `wireguard` | O watcher virou um processo deste container. |
| `frontend` | A SPA é servida pela API (`src/spa.rs`): mesma porta, mesma origem, sem proxy e sem CORS. |
| `postgres` | Continua um serviço: PostgreSQL 18 com volume próprio, sem porta publicada. Bancos `netmonitor` (sistema) e `netmonitor_logs` (syslog). Ver [ADR 020](adr/020-postgresql-padrao-do-container.md). |

**O processo da API continua sem executar `wg` e sem `docker exec`.** Ele
escreve `<iface>.conf` e lê `<iface>.status` num diretório combinado
(`WG_CONFIG_DIR`); quem aplica é o watcher. O que mudou foi a distância entre os
dois — de container para processo vizinho —, não o contrato. O entrypoint chama
a aplicação com `setpriv --inh-caps=-all`: o `NET_ADMIN` concedido ao container
não chega a ela.

**O processo da API também não monta o socket da Docker Engine.** Quem monta é
o **agente local** (`netmonitor-agent`), um container ao lado da API com o mesmo
binário dos agentes remotos; a API o comanda pelo canal dos agentes
([ADR 011](adr/011-agente-remoto.md)), e ele fala com a Engine pelo `bollard`
— sem `docker exec` nem shell ([ADR 010](adr/010-docker-engine-api.md)). O
socket equivale a administração do host; com ele fora da API, um
comprometimento dela só alcança o que `LOCAL_AGENT_ALLOW` libera e nunca os
containers marcados com `com.netmonitor.protected`. Mutações e exportação de
volume continuam exclusivas de `admin` e auditadas
([ADR 014](adr/014-docker-local-pelo-agente.md)).

A camada Docker (crate `servers`, `crates/servers/src/docker/`) separa a
**fonte** dos dados crus (`source.rs`, trait `DockerEngine`) do
**mapeamento** para DTO, da redação de segredos e das regras (`engine.rs`). No
agente a fonte é `LocalEngine`, o `bollard` pelo socket; na central,
`AgentEngine` (`remote_engine.rs`), o mesmo contrato pelo canal. Todo host
Docker — o desta central inclusive — é um agente, com a chave `agent-<id>`
(`HostKey`, `netmonitor_core::agents`; resolvida em `docker/hosts.rs`).

### Estáticos

O `dist` da SPA é copiado para `/app/web` e servido pelo `ServeDir`:

- tudo com `no-cache`, isto é, guarde mas revalide: o build do Flutter usa nomes
  fixos (`main.dart.js`), sem hash. O service worker (`netmonitor_push_sw.js`)
  só recebe push, não guarda arquivo;
- o `.gz` de cada arquivo é gerado **no build da imagem** e entregue pelo
  `precompressed_gzip` a quem aceita gzip. Comprimir por request gastaria CPU
  para produzir sempre o mesmo byte.

Rota virtual do Vue Router funciona pelo `fallback` do `ServeDir` para o
`index.html`. Rotas registradas vencem o fallback, então `/api/*` nunca é
confundido com arquivo — e é por isso que a identificação do serviço saiu de
`GET /` para `GET /api/info`.

### Modos de instalação

- **Standalone** — `docker compose up -d` com as imagens publicadas
  (`ghcr.io/maxupunk/netmonitor` e `netmonitor-agent`, mesma
  `NETMONITOR_VERSION`; ver [instalação com Docker](instalacao_docker.md)). A
  aplicação e o agente local do Docker; sem o serviço `netmonitor-agent`, um
  container só. Compilar do código é o override `docker-compose.build.yml`.
- **Central com agentes remotos** — o `netmonitor-agent` em outro site (ADR
  011), cadastrado em Servidores remotos: só disca para a central e **nunca**
  acessa o banco dela. O `task probe_run` da imagem da central serve ao arranjo
  `VPN_PROBE_EXTERNAL`: o `backend-cli` pede banco e `JWT_SECRET` ao subir.
- **Central com túnel** — os equipamentos remotos chegam pela `wg0` do próprio
  container e são medidos direto.
- **Instalação grande** — `DATABASE_URL` (e `SYSLOG_DB_URL`) para um Postgres externo e, se o ciclo
  de monitores começar a disputar CPU com a API, `SCHEDULER_ENABLED=false` no
  servidor mais um container só com `task scheduler_loop`.

## 4. Organização do código

O backend é um workspace Cargo ([ADR 017](adr/017-arquitetura-modular.md)). O
pacote raiz é **só o ponto de montagem**; o domínio mora em `crates/`, um crate
por área, e a regra de dependência é garantida pelo `Cargo.toml` de cada um.

```text
backend/                 workspace Cargo; o pacote raiz (`backend`) é o ponto de montagem
├── src/
│   ├── app.rs           Hooks do Loco: rotas de todos os crates, initializers, tarefas
│   ├── registries.rs    o que cada área contribui: políticas, checkers, grupos de monitores,
│   │                    rotinas e retenção do scheduler, comandos e Docker do agente, acesso
│   │                    ao equipamento, catálogo da IA, CentralServices de Rede, VPN e
│   │                    assistente — único lugar (com app.rs e initializers) que nomeia área
│   ├── initializers/    process_deps (todos os modos, instala os registros) + os do servidor
│   ├── tasks/           comandos de CLI (o ciclo do scheduler, o probe, os registros)
│   ├── bin/             backend-cli e netmonitor-agent (que monta o agente com os registros)
│   └── spa.rs           o dist do frontend
├── crates/
│   ├── core/            contratos e kernel compartilhado com as áreas: models (+ entidades
│   │                    geradas), shared (erros, transação, paginação, cofre, rate limit),
│   │                    events, areas (AreaPolicy, AreaPolicies), agents (canal, hub, pontes,
│   │                    cadastro, AgentCommandHandler/Dispatcher, HostDocker), routines
│   │                    (Routine, RetentionJob, cadência), monitoring (MonitorChecker,
│   │                    MonitorGroup, CheckDeps, guardas), network_tools (ICMP DGRAM, TCP,
│   │                    UDP, vizinhos, NAT, IP público), devices (adapters, sistemas,
│   │                    DeviceAccess, cadência SNMP, peer de VPN), classifier, ai (contrato
│   │                    das ferramentas), alerts (contratos, feed), notifications, audit,
│   │                    storage, telemetry, preferences, roles, vpn_probe
│   ├── nucleo/          o Núcleo: services/ (monitoramento e ciclo do scheduler, alertas,
│   │                    notificações e Web Push, dispositivos, syslog, sondas e agentes —
│   │                    incluindo o runtime do host do agente —, usuários e autenticação,
│   │                    configurações, dashboard, tarefas agendadas, backup, ferramentas da
│   │                    IA do núcleo, assistente inicial), controllers/, dtos/, views/,
│   │                    mailers/; depende só de `core` e `agent-protocol`
│   ├── agent-protocol/  contrato de fio central ↔ agente; não depende de crate do workspace
│   ├── network/         área Rede: descoberta (+ despacho ao agente e ao probe), fabricantes,
│   │                    varredura de portas, SNMP (+ monitor e grupo `snmp`), topologia,
│   │                    redes, plugins de dispositivo (ADR 012) e o acesso ao equipamento,
│   │                    espelho de pacotes, motores de vazão (ADR 015), as rotinas da
│   │                    base, os comandos da Rede no agente e as rotas — a base da área
│   ├── network-wifi/    submódulo da Rede: clientes Wi-Fi, mapa (distância, roaming), vigia e datasets `wifi_client`/`wifi_roaming`
│   ├── network-link-tests/ submódulo da Rede: testes de enlace (ADR 015), agendamentos
│   │                    e retenção — os dois dependem só do core e da base da área
│   ├── servers/         área Servidores: docker (+ comandos e Docker do host no agente),
│   │                    databases, deploys (deploy contínuo, ADR 021), monitor de
│   │                    container, rotas /api/docker, /api/databases e /api/deploys
│   ├── vpn/             área VPN: servidor, peers, IPAM, chaves, config/status do watcher,
│   │                    perfis de cliente, telemetria dos túneis (rotina), rotas /api/vpn
│   └── assistant/       o assistente: chat e harness, provedores de LLM, Decisor, rotinas
│                        automáticas, marcações, conversas, rotas /api/ai
├── src/migrator.rs      o Migrator: esquema do core + o de cada área (crates/*/src/migrations),
│                        uma migration por tabela; helpers em netmonitor_core::schema
├── config/              development.yaml, test.yaml, production.yaml
├── examples/spikes/     protótipos que sustentam as ADRs
└── tests/               requests/, models/, conventions/ (inclui a regra de arquitetura)
```

Regra de dependência:

```text
backend (montagem)  ──▶  todos os crates
nucleo, network, servers, vpn, assistant  ──▶  core, agent-protocol
core  ──▶  agent-protocol
área  ─╳─▶  outra área, nucleo          (proibido; conversa por trait do core)
```

O que o núcleo pede a uma área chega por um registro instalado no
`shared_store` pelo `after_context` (vale para o servidor e para as tarefas):
`MonitorCheckers`, `MonitorGroups`, `AreaRoutines`, `AreaPolicies`,
`AgentCommandDispatchers`, o `DeviceAccess`, o `Classifier` e o catálogo da IA.
O que uma área pede à central chega pelo `CentralServices` dela,
implementado em `src/registries.rs` com os serviços do `nucleo`. O agente
remoto recebe as peças das áreas do binário (`AgentHost`). Nenhuma área
depende do `nucleo`, então mexer nele recompila só ele e o ponto de montagem.
`tests/conventions/architecture.rs` guarda o que o compilador não vê: os
manifestos, que só o ponto de montagem nomeia área e que toda área tem
consumidor.

Neste documento, um caminho `services/…` sem crate é do `nucleo`
(`crates/nucleo/src/services/…`).

### Adapters de dispositivo

Toda variação por sistema operacional ou família de equipamento parte de
`netmonitor_core::devices::adapters`. O contrato `DeviceAdapter` concentra identidade,
evidências de detecção, meios de acesso, classificação e vínculos com adapters
especializados. O registro define a ordem pública e é consumido por cadastro,
discovery, Syslog e VPN.

O Syslog usa `SyslogConfigurationAdapter` para gerar comandos, identificar o
equipamento, emitir a linha de teste e interpretar extensões de dialeto. A VPN
usa `VpnProfileGenerator` para gerar artefatos e regras de firewall. O frontend
não possui enum/mapa próprio dessas plataformas: usa os cards e capacidades da
API. Ver [ADR 009](adr/009-device-adapters.md).

`devices/capabilities.rs` tem outra responsabilidade: deriva capacidades já
comprovadas por interfaces, métricas, eventos e logs persistidos. Ela não
confunde “a plataforma suporta” com “este equipamento respondeu”.

## 5. O ciclo de monitoramento

É o coração do sistema. O processo `scheduler` roda `run_cycle` em laço, uma vez
a cada `SCHEDULER_INTERVAL_SECONDS` (padrão 5 s), em
`src/tasks/scheduler_run.rs`:

```text
run_cycle (a cada 5 s, no mesmo processo)
   │
   ├─ monitores vencidos (next_run_at <= now)
   │     ├─ lote de até 50, com no máximo 16 execuções concorrentes
   │     ├─ monitor tem probe? → enfileira em `probe_tasks`
   │     └─ não tem, ou o probe está offline? → executa local (`run_monitor`)
   │
   ├─ discovery: agenda redes vencidas e despacha uma run local em background
   ├─ VPN: sincroniza telemetria dos túneis
   ├─ watchdog: probe sem heartbeat vira `offline`
   └─ data_pruner (a cada 1h): aplica as janelas de retenção
```

**Prazos de guarda.** Quase todos vêm do ambiente (`RETENTION_*`, em
`maintenance/data_pruner.rs`). Dois são do administrador, em Configurações ›
Sistema (`GET`/`PUT /api/settings/history-retention`, em
`system_settings.history_retention`, 120 dias por padrão), cada um com o seu
`RetentionJob`:

- **histórico por hora dos monitores** (`monitor_results_hourly`): mínimo de 31
  dias, porque o mapa de calor e a disponibilidade leem até 30; uma
  `BASELINE_WINDOW_DAYS` maior sobe esse mínimo junto;
- **padrões de log que pararam de aparecer** (`log_templates`): a tabela só
  guarda a primeira aparição, então cada purga anota em
  `system_settings.syslog.template_sightings` o último dia em que cada padrão
  apareceu, antes de as linhas de log vencerem
  (`syslog/template_retention.rs`). Padrão sem anotação começa a contar no dia
  da primeira passada. Nunca saem o que uma pessoa classificou nem o que casa com uma
  regra de alerta de log, ligada ou não (nem o que **pode** casar: linha cortada
  ou número diferente do exemplo guardado); o palpite do Decisor não segura.

Nada sai nos primeiros 7 dias desta versão, nem nos 7 seguintes a uma
restauração (`history_retention.grace`): a tela diz quando a limpeza começa e
quanto vai apagar, e mudar o prazo não encurta essa carência. A restauração fica
com o maior entre o prazo de antes e o do arquivo. Prazo ilegível para a
limpeza até alguém salvar de novo. Cada lote relê o prazo na própria transação,
para uma restauração no meio da purga não perder o que trouxe.

**Falha de tarefa agendada.** A primeira falha de uma sequência vai por Web
Push a quem assina a tarefa e aos administradores que podem vê-la
(`scheduled_tasks/failure_notice.rs`); enquanto ela continuar falhando, o aviso
não se repete. "Rodar agora" não avisa.

O ciclo **não** lê o `event_outbox`: os eventos que ele publica chegam aos
outros processos pelo `NOTIFY` do próprio commit. Com várias instâncias, só o
processo líder da função `Scheduler` roda o ciclo ([ADR
025](adr/025-varios-processos-lider-e-notify.md)). Ver [§9](#9-tempo-real).

Rodar o ciclo em laço dentro de um processo, em vez de um subprocesso por tique,
é o que faz as cadências internas valerem: telemetria de VPN a cada 10 s,
histórico de tráfego a cada 30 s, purga a cada hora. Elas são memória de
processo — com um processo novo por tique, todas rodariam a cada 5 s
([ADR 007](adr/007-scheduler-processo-unico.md)).

Para forçar uma passada à mão: `backend-cli task scheduler_run`, que roda
**um** ciclo e sai.

Depois de executar, `next_run_at` avança a partir do horário **previsto**, não
do horário real — é o que evita deslocamento acumulado.

**Fallback local obrigatório.** Se o probe está offline, o scheduler tenta a
execução local antes de reportar `unknown`. Não remova essa tratativa: sem ela,
perder o probe significa perder o monitoramento inteiro em silêncio.

### Contrato de resultado

Todo checker devolve a mesma estrutura (`services/monitoring/contracts.rs`):
status (`up`/`down`/`warning`/`unknown`), início, fim, duração, mensagem,
métricas e dados livres. O `result_processor` grava `monitor_results`, extrai
`metrics`, recalcula o estado do dispositivo e alimenta o motor de alertas.

Os cinco checkers são `ping`, `http`, `tcp`, `dns` e `snmp`
(`services/monitoring/checkers/`).

### Guarda adaptativa de latência externa

Antes de avaliar qualquer regra baseada em latência, o
`alerts/adaptive_latency` classifica monitores HTTP/HTTPS, DNS, TCP e ping como
internos ou externos. Em modo automático, destinos SaaS, FQDNs públicos e IPs
públicos usam a guarda; redes privadas, nomes locais e demais tipos preservam
as regras fixas. O operador pode forçar `adaptive` ou `fixed` em
`configuration.latencyAlertPolicy`.

Para um destino externo, o limiar efetivo é o maior entre a média histórica
mais o percentual configurado, a média mais um aumento absoluto mínimo e a
banda estatística de 3σ. O alerta só é liberado após X resultados consecutivos
acima desse limiar; a sequência é reconstruída de `monitor_results`, portanto
reiniciar o processo não apaga confirmações. Essa confirmação substitui a
janela temporal da regra para os fatos de latência, evitando somar duas esperas.

Cada resultado da sequência é cruzado com `inBps` e `outBps` da interface
declarada como WAN/Uplink. A capacidade contratada de download/upload tem
precedência; sem ela, usa-se a velocidade negociada da interface. Uma amostra
acima do percentual de saturação interrompe a sequência, porque a elevação de
latência é explicada pelo uso normal do link. O sistema só infere a origem
quando encontra uma única WAN compatível no site; ambiguidade ou falta de
telemetria nunca é inventada como saturação e não silencia o alerta.

A guarda remove apenas fatos de tempo (`latencyMs`, desvio, Z-Score, conexão e
resolução) durante aprendizado, confirmação ou saturação. Indisponibilidade,
perda de pacotes, erro HTTP e falha DNS continuam independentes. O diagnóstico
completo segue em `alert_events.data.adaptiveLatency`, em
`GET /api/monitors/:id/baseline` e no payload SSE `monitor:result`. A tela faz
uma leitura HTTP inicial e depois atualiza a decisão diretamente em memória pelo
stream compartilhado, sem polling nem refetch por resultado.

### Confirmação de alcance quando o ICMP não responde

O checker de ping continua responsável por uma tentativa ICMP. A camada
`monitoring/ping_diagnostics` coordena `1 + retry_count` tentativas e, somente
quando todas terminam com perda de 100%, testa no máximo três portas TCP. As
portas vêm primeiro de monitores TCP habilitados do mesmo dispositivo e
`probe_id`, depois do discovery mais recente para o mesmo IP e origem. Essa
lista segue numa configuração transitória `_diagnostics`: ela chega à execução
local, manual e ao probe remoto, mas nunca é salva em `monitors.configuration`.

Uma conexão aceita (`open`) ou recusada por RST (`closed`) prova que o host
responde e converte o resultado em `warning`, com
`reachabilityCause: icmp_filtered`. Timeout, filtragem, rota inalcançável e
erros permanecem inconclusivos e mantêm o resultado `down`; ausência de
resposta TCP nunca é apresentada como certeza de bloqueio. As sondagens usam
TCP `connect`, em paralelo, com teto de 1,5 s e uma repetição apenas para
silêncio. Como `_diagnostics` acompanha a tarefa do probe, ICMP e TCP são
observados do mesmo ponto da rede.

### Porta desligada de propósito

`device_interfaces` tem dois campos parecidos: `admin_status` é a **escolha do
operador** de acompanhar a porta nesta central, que a coleta respeita;
`device_admin_status` é o `ifAdminStatus` que o **equipamento** informou na
última leitura (`NULL` = desconhecido: porta criada à mão ou agente que não
informa, que se comporta como antes). Com ele em `down` a tela mostra
"Desligada", e não "Sem link", a porta não é avaliada pelas regras e o alerta
aberto fecha. Religada sem link também não alerta: ela ainda não subiu
(`interface_monitoring::baseline`); a queda volta a valer depois do primeiro
link. Religada já com link, a velocidade lida enquanto estava desligada não
serve de comparação. Porta `up` no equipamento com `admin_status` `down` (uma
escolha, ou o valor que versões antigas copiavam do equipamento) aparece como
"Ligada no equipamento, sem acompanhamento aqui", com a ação Acompanhar, também
em lote (`PATCH /api/devices/{id}/interfaces/monitoring`); nada muda sozinho.

## 6. Fila de tarefas dos probes

A fila é **persistente**, na tabela `probe_tasks` — não em memória. Quem
enfileira é o scheduler; quem entrega é a API, em `GET /api/probes/tasks`. Uma
fila em memória funciona nos testes e nunca em produção: o probe consultaria uma
fila sempre vazia e todo monitor atribuído a probe ficaria parado em `unknown`.

Discovery remoto não cria monitor fictício em `probe_tasks`: a própria linha
`discovery_runs` com `probe_id` e status `pending` é a fila persistente. O
endpoint entrega essas linhas em `discoveryTasks`; o agente executa os mesmos
scanners puros, devolve `discoveryResults` e somente o servidor central grava
`discovery_results`. Resultados de monitor e discovery usam buffers offline
separados no probe.

- Um monitor tem no máximo **uma** tarefa pendente.
- Tarefa parada além do TTL é descartada: probe que volta depois de um tempo
  fora executa uma checagem atual por monitor, não uma avalanche de vencidas.
- Probe sem heartbeat além do limite é marcado `offline` pelo watchdog
  (`services/probes/liveness.rs`).

### Ciclo de vida do probe

1. **Registro** — `backend-cli task probe_register` gera o token e o imprime
   **uma única vez**; o banco guarda só o `sha256`.
2. **Autenticação** — header `X-Probe-Token` em toda requisição. Fora do guarda
   JWT: o probe não tem sessão de usuário.
3. **Heartbeat** — `POST /api/probes/heartbeat`.
4. **Tarefas** — `GET /api/probes/tasks`.
5. **Resultados** — `POST /api/probes/results`.
6. **Offline** — os resultados vão para um buffer local
   (`services/probes/buffer.rs`) e sobem quando a conexão volta.

O probe **não** recebe comando de shell. As tarefas são de tipos previamente
definidos; qualquer coisa fora do catálogo é rejeitada.

### Varredura de rede

- CIDRs IPv4 e IPv6 são expandidos em lotes de 1.024 até o fim, sem corte.
- ICMP não é pré-condição: TCP e SNMP/UDP são testados em todos os IPs do lote.
- O scanner TCP usa `tokio::net::TcpStream`, sem raw socket/capability, com
  limite global e por host, retries transitórios e perfis de carga.
- O cliente SNMP usa `async-snmp`: transporte UDP compartilhado, correlação de
  origem/request ID, GETBULK com fallback GETNEXT e SNMPv3 USM com cache de
  engine e chaves derivadas.
- O fabricante de um MAC vem do registro do IEEE (MA-L/MA-M/MA-S, tabela
  `oui_vendors`, baixado pelo servidor a cada 30 dias — `OUI_AUTO_UPDATE`,
  `OUI_SOURCES`) com a base embutida como reserva offline; a consulta é em
  memória, pelo bloco mais específico. A tabela fica fora do backup: é dado
  público, baixado de novo.
- **Credenciais SNMP são perfis** (`snmp_profiles`, "Credenciais SNMP" em
  Configurações › Rede, `/api/snmp/credentials`): comunidade (v1/v2c) ou
  usuário USM v3 (autenticação MD5/SHA-1/SHA-2, privacidade DES/3DES/AES,
  `contextName` opcional), com comunidade e senhas cifradas com a
  `ENCRYPTION_KEY` e devolvidas à tela só como máscara. O dispositivo aponta
  para um perfil (`devices.snmp_profile_id`, FK `RESTRICT`: credencial em uso
  não se apaga — a API responde 409 dizendo quem usa).
- **Um caminho de resolução** (`netmonitor_core::devices::snmp_credentials`):
  perfil do dispositivo → perfil padrão (`is_default`) → `public`/v2c de
  fábrica. A coleta (`snmp::service::device_config`), o "Testar agora", a
  identificação do equipamento, o leitor de saúde do teste de enlace e o
  script da VPN passam por ele; o cliente converte a credencial em
  `SnmpConfig::from_credentials`. Monitor SNMP de dispositivo grava só alvo e
  métrica: a credencial entra na hora de rodar
  (`snmp_credentials::execution_configuration`, chamado por
  `ping_diagnostics::prepare_configuration` nos três caminhos de execução).
- A descoberta tenta os perfis cadastrados (o padrão primeiro; sem nenhum,
  `public` em v2c e v1) e grava em `data.snmp.profileId` qual respondeu —
  adotar o host já cria o dispositivo apontando para ele. O segredo nunca
  entra no resultado descoberto, e o agente remoto (que não recebe segredos da
  central) varre só com o `public` de fábrica.
- **A tabela ARP de um roteador lida por SNMP (`snmp_arp`) é pista, não prova
  de presença**: ela lembra IPs que o aparelho já deixou. No mesmo enlace, um
  IP que só o roteador conhece não entra no resultado; em rede roteada ele
  aparece na descoberta, mas a auditoria de IP/MAC duplicado o ignora.

## 7. Esquema de dados

47 tabelas no banco principal, mais o banco de logs com migrator próprio. A
lista e a ordem de criação moram em `src/models/tables.rs` (`CREATION_ORDER`) —
pai antes de filho, por causa das FKs — e são a mesma ordem das migrations. Um
teste garante que as duas não divirjam; este documento não repete a lista.

**O sistema está em produção desde 2026-11-25.** Migration publicada nunca é
editada: mudança de esquema é uma migration nova, no fim da lista, que leva o
banco instalado ao esquema novo sem perder dados e também vale num banco vazio
(AGENTS.md §3). As migrations publicadas até essa data são a base consolidada
do DB-02.

Notas que valem mais que a lista:

- **`devices.ip_address`** é o endereço primário, único dentro da rede
  (`unique(network_id, ip_address)`). Endereços secundários e MACs vêm das
  interfaces em `device_interfaces`.
- **`monitors.configuration`** é JSON: cada tipo de monitor tem os seus campos
  (`{"host", "packetCount"}` para ping, `{"url", "method",
  "acceptedStatusCodes"}` para HTTP).
- **Tabelas append-only** (`monitor_results`, `metrics`, `event_outbox`,
  `probe_tasks`) têm só `created_at`. As duas primeiras
  são as de maior volume e recebem inserção em rajada; uma coluna de 8 bytes que
  nunca é lida, vezes milhões de linhas, é escrita jogada fora.
- **FKs anuláveis com `CASCADE`** existem de propósito (`probes.site_id`,
  `networks.site_id`, `devices.site_id`, `monitors.device_id`, as três de
  `alert_rules`). Por isso as FKs são declaradas à mão em
  `netmonitor_core::schema`, e não pelo `refs` do Loco, que derivaria a ação da
  nulabilidade.
- **`auth_tokens` não existe.** A autenticação é JWT stateless.
- **Não existe usuário semeado em produção.** Banco vazio significa instalação
  pendente: o frontend manda para `/setup` e o primeiro usuário nasce ali,
  autorizado pelo token de instalação (`SETUP_TOKEN` ou sorteado no boot e
  guardado em `system_settings`, chave `auth.setup_token`). Ver
  `services/auth/setup.rs`. As fixtures com `admin@monitor.local` valem só para
  `cargo loco db seed` em teste/desenvolvimento.
- Os índices têm **nome explícito**, nunca o que o banco derivaria.

## 8. API

Prefixo `/api`, vindo do `AppRoutes::prefix` em `src/app.rs` — não do
controller. `GET /`, `_ping` e `_health` ficam **fora** do prefixo e fora da
autenticação.

Tudo abaixo de `/api` passa pelo guarda JWT (`controllers/auth_guard.rs`), com
duas exceções: `/api/auth/*` e as rotas de agente do probe, que se autenticam
por `X-Probe-Token` dentro do handler.

Não há cadastro aberto nem recuperação de senha por e-mail: quem cria usuário e
redefine a senha dos outros é o administrador (`/api/users`); cada um troca a
própria em `PUT /api/auth/password`. Quem perdeu o único administrador cria
outro com `backend-cli task user:create`.

```text
GET  /                              identificação do serviço (health check)

GET  /api/auth/setup                a instalação ainda espera o 1º usuário?
POST /api/auth/setup                cria o 1º usuário (token de instalação)
POST /api/auth/login | /logout
PUT  /api/auth/password             troca a própria senha (a atual e a nova)
POST /api/auth/stream-ticket        bilhete de uso único do SSE no navegador
GET  /api/auth/me | /current | /verify/{token} | /magic-link/{token}

GET|POST         /api/users                 GET|PUT|DELETE /api/users/{id}

GET|POST         /api/sites                 GET|PUT|DELETE /api/sites/{id}
GET|POST         /api/networks              GET|PUT|DELETE /api/networks/{id}
POST             /api/networks/{id}/scan
GET|POST         /api/devices               GET|PUT|DELETE /api/devices/{id}
GET              /api/devices/{id}/monitors | /metrics | /events | /interfaces
GET|POST         /api/monitors              GET|PUT|DELETE /api/monitors/{id}
POST             /api/monitors/{id}/run | /enable | /disable
GET              /api/monitors/{id}/results | /alerts

GET  /api/discovery/runs | /runs/{id} | /environment | /conflicts
POST /api/discovery/scan | /scan-cancel | /check-conflicts
GET  /api/vendors/lookup?mac= | /status    POST /api/vendors/refresh
DELETE /api/discovery/cleanup

GET  /api/topology?siteId=                 POST /api/topology/links
PUT|DELETE /api/topology/links/{id}        POST /api/topology/unmanaged-switch
POST /api/topology/recalculate             GET  /api/topology/path?from=&to=
GET|PUT|PATCH /api/topology/layout?siteId=   (PATCH funde só os nós enviados)
     (SSE: topology:updated, topology:layout_updated {siteId}; aresta com
      id negativo = hierarquia parentId, -id do filho)

POST /api/link-tests/plan                  POST /api/link-tests  (confirm: true → 202 {id})
GET  /api/link-tests?deviceId=&linkId=&status=&kind=&since=&page=&perPage=
GET  /api/link-tests/{id}  (com amostras)  POST /api/link-tests/{id}/cancel
GET|POST /api/link-test-schedules          GET|PUT|DELETE /api/link-test-schedules/{id}
POST /api/link-test-schedules/{id}/run
     (SSE: link_test:updated — snapshot enquanto roda —, link_test:sample,
      link_test_schedule:updated {id}; escrita é de operator/admin; 409 com
      dispositivo já em teste ou 2 testes no sistema)

GET|POST /api/probes                       GET|PUT|DELETE /api/probes/{id}
POST     /api/probes/{id}/revoke | /test
POST     /api/probes/heartbeat | /results  GET /api/probes/tasks   (X-Probe-Token)

GET|POST /api/alert-rules                  PUT|DELETE /api/alert-rules/{id}
GET      /api/alert-rules/catalog          POST /api/alert-rules/catalog
GET      /api/alerts                       POST /api/alerts/{id}/acknowledge | /silence | /verify

GET  /api/events                           GET /api/events/stream   (SSE)
GET  /api/dashboard/layout                 POST /api/dashboard/layout
GET  /api/backup/export                    POST /api/backup/preview | /restore
POST /api/backup/system/run                POST /api/backup/system/run/{id}/cancel
     (SSE: backup_plan:run — a cópia em andamento e "cancelando")
POST /api/databases/{id}/backups           POST /api/databases/backups/{id}/restore
POST /api/databases/jobs/{id}/cancel       (window: o efeito confirmado na tela)
     (SSE: database_jobs:updated; o que cancelar faz em cada etapa: ADR 013)

POST /api/snmp/test                        POST /api/devices/{id}/snmp/scan | /poll | /apply-monitors
POST /api/port-scan
POST /api/dns/lookup | /benchmark          GET /api/dns/performance
GET|POST /api/dns-servers                  PUT|DELETE /api/dns-servers/{id}

GET  /api/docker/hosts                     DELETE /api/docker/log-streams/{id}
     (o resto é por host: /api/docker/hosts/{agent-<id>}/...)
GET  .../status | /metrics | /history | /history/containers/{name}
GET  .../containers | /containers/{id} | /containers/{id}/logs
POST .../containers/{id}/start | /stop | /restart | /update | /logs/follow
DELETE .../containers/{id} | /containers/{id}/logs
GET  .../volumes | /volumes/{name} | /volumes/{name}/export
DELETE .../volumes/{name}
GET|POST .../networks                      GET|DELETE .../networks/{id}
POST .../networks/{id}/connect | /disconnect
GET  .../images | /images/{id}             DELETE .../images/{id}
POST .../images/prune | /images/pull
GET  .../compose                           POST .../compose/{project}

GET|PUT  /api/vpn/server                   POST /api/vpn/server/preflight | /detect-endpoint
GET|POST /api/vpn/peers                    PATCH|DELETE /api/vpn/peers/{id}
GET      /api/vpn/peers/next-ip            GET /api/vpn/peers/{id}/config | /qrcode
POST     /api/vpn/peers/{id}/rotate | /firewall-hints
PATCH    /api/vpn/peers/{id}/access        (enabled, expiresAt: desativar e validade)
```

### Backup de configuração

`GET /api/backup/export` devolve um JSON com as 13 tabelas de configuração
(`services::backup::service::BACKED_UP_TABLES`). Ficam de fora a telemetria — é
histórico, cresce sem limite e volta a ser produzida no ciclo seguinte — e
`users`, porque conta de acesso não é configuração e restaurá-la trocaria as
credenciais de quem está operando.

`POST /api/backup/restore` apaga a configuração atual e o histórico que depende
dela, e recarrega o arquivo **preservando os ids**. Preservar o id não é
detalhe: `monitors`, `alert_rules`, `device_links` e `vpn_peers` guardam FKs, e
renumerar significaria reescrever cada referência — inclusive as que vivem
dentro de JSON. Tudo roda em uma transação; no PostgreSQL as sequências são
realinhadas no fim, senão o próximo cadastro feito pela tela colidiria com um id
restaurado.

O arquivo carrega `probes.token_hash`, as credenciais SNMP (`snmp_profiles`), as
chaves da VPN e as chaves de API da IA cifradas com a `ENCRYPTION_KEY` da
instalação — restaurar em outra instalação só devolve VPN, SNMP e provedores de
IA funcionais com a mesma chave. Um backup antigo, com as chaves de IA em claro,
continua valendo: a rotina do assistente as cifra em até 5 minutos.


### Convenções de contrato

- **`camelCase` em todo DTO.** Não é estilo: `tests/conventions/camel_case.rs`
  falha se faltar, e não há exceção.
- **Erros** saem como `{"message": "..."}`, em português — é o que o frontend lê.
  **Todo 500** — `AppError::Internal`, erro do Loco ou pânico — sai como
  `{"message", "incidentId"}` com o cabeçalho `x-incident-id`: um código de 8
  caracteres que também está na linha do log com método, caminho e causa (no
  pânico, a mensagem e o `arquivo:linha`). Quem faz isso é o middleware
  `services/shared/incident.rs`, por fora dos do Loco; não devolva o corpo
  `internal_server_error` do framework nem registre um 500 sem o código.
- **Paginação** no envelope `{data, meta}` (`services/shared/pagination.rs`), e
  não no `PaginationResponse` do Loco: o `useInfiniteList` do frontend decide o
  fim da lista por `meta.currentPage >= meta.lastPage`.
- **Modo dual**: endpoints de lista devolvem array cru sem `?page` e o envelope
  paginado com `?page`.

## 9. Tempo real

O frontend consome `GET /api/events/stream` (SSE). Eventos publicados incluem
mudança de estado de dispositivo, resultado de monitor, abertura e resolução de
alerta, conexão e desconexão de probe, dispositivo descoberto, progresso de scan
e atualização de topologia.

**Versão nova com o painel aberto.** Logo depois de `stream:connected`, a central
manda o snapshot `system:version`. A PWA o compara com a versão com que foi
compilada (`APP_BUILD_VERSION`, do `Dockerfile`; num build local, com a primeira
que recebeu). Atualizar a central derruba o stream, então a aba descobre a
diferença ao reconectar e oferece **Recarregar**, que pede confirmação e pode ser
adiado por 4 h. Antes de recarregar, ela rebaixa os arquivos do app ignorando o
cache HTTP e apaga caches de service worker antigo. O app Android ignora o evento:
ele se atualiza pelo APK.

O módulo Docker não usa polling no navegador. Um único produtor no processo
`server` coleta estado e métricas em ciclo curto e inventário em ciclo mais
espaçado, publicando `docker:snapshot` e `docker:inventory` no mesmo stream SSE.
O ciclo só consulta a Engine quando `EventBus::has_subscribers()` é verdadeiro;
quantas abas estiverem abertas recebem a mesma amostra. Mutações administrativas
forçam os dois snapshots imediatamente. O dashboard não renderiza seu resumo
quando o snapshot informa que a Engine está indisponível.

As métricas Docker seguem a mesma semântica do CLI: CPU nasce do delta entre
duas amostras e memória representa o working set (`usage - inactive_file` no
cgroup v2; `usage - total_inactive_file` no v1). Falhas isoladas de coleta são
marcadas como snapshot parcial, sem fazer a Engine inteira parecer offline.

As séries numéricas de um equipamento viajam no próprio `monitor:result`.
O frontend aplica `metrics` diretamente nas stores e oferece localmente o alias
`metric:recorded` aos gráficos; não existe segundo evento durável nem refetch.
Memória publica o trio `memory_usage`, `memory_used_bytes` e
`memory_total_bytes`, sempre medido pela fonte, nunca inferido pela interface.
Na apresentação, `memory_used_bytes` e `memory_total_bytes` são os valores
principais; `memory_usage` fica restrito ao contexto secundário, às cores e aos
limiares percentuais de alerta.

Telemetria Docker é efêmera e não grava no `event_outbox`: persistir amostras
de três em três segundos faria o banco crescer sem valor histórico. Os eventos
de domínio duráveis descritos abaixo continuam gravando a linha.

**Entre processos, os eventos vão por `LISTEN`/`NOTIFY`** ([ADR
025](adr/025-varios-processos-lider-e-notify.md)). O barramento (`EventBus`) é
um `broadcast` em memória; o que atravessa para os outros processos da central
é do `EventFanout` escolhido no boot pelo dialeto do banco
(`netmonitor_core::cluster::Coordination`):

- **Evento de domínio** (`publish`): a linha do `event_outbox` e o
  `pg_notify('netmonitor_events', …)` saem na mesma transação — o aviso só é
  entregue no commit, e não há cursor a pular `id`.
- **Snapshot** (`publish_snapshot`), **esquecimento** (`forget_snapshots`) e
  **efêmero** (`publish_ephemeral`): só o aviso. O snapshot chega aos outros
  processos **como snapshot** (tipo + chave) e entra no cache deles: a aba que
  conecta em qualquer processo recebe o estado atual logo depois de
  `stream:connected`.
- O que não cabe nos 8000 bytes do `NOTIFY` ganha linha no outbox (com
  `snapshot_key`, se for snapshot) e o aviso leva só o `id`.
- Cada processo PostgreSQL escuta o canal (`events::fanout::postgres`). Ao
  começar a escutar, e depois de uma queda da conexão de escuta, ele relê do
  outbox o que outros processos gravaram na lacuna e manda `resync` — os
  outros reanunciam os snapshots que produziram.
- No SQLite (testes) há um processo só: a linha é gravada e não há a quem
  avisar.

## 10. Módulo VPN

- O código da área mora em `crates/vpn` (`netmonitor_vpn`, depende só do
  `core`). O que é do núcleo por natureza ficou nele: o cofre efêmero
  (`netmonitor_core::shared::secret_store`, também usado pelo enrollment dos
  agentes e pelas senhas de sessão dos plugins), a topologia e o nome do
  `vpn-probe` (`netmonitor_core::vpn_probe`) e o registrador dele
  (`services/probes/vpn_registrar.rs`). A transição de cada túnel é da área:
  o dataset `vpn_peer` (`netmonitor_vpn::alerts::vpn_peer`, um `AlertDataset`)
  e o observador (`alerts::watcher`), que o entrega ao motor de alertas pelo
  `CentralServices` da VPN.
- O `server` gera as chaves em Rust puro (`x25519-dalek`), sem depender do
  binário `wg` e sem `NET_ADMIN`.
- A **chave privada de um peer nunca vai ao banco**: vive num cofre em memória
  até a primeira leitura. Depois disso, só rotacionando.
- **Desativar e validade de um peer** (`peer_access`): o acesso é deduzido da
  linha (`Model::access(now)`: ativo, desativado ou vencido) e só o ativo entra
  no `<iface>.conf`. IP, chaves e histórico ficam, e ele volta com a mesma
  configuração. A conferência periódica do arquivo (10 s, com o `now` do ciclo)
  é quem faz o prazo vencer. No corte, os monitores que medem o **endereço da
  VPN** do dispositivo são pausados (guardados em `paused_monitor_ids`) e os
  alertas deles e do túnel fecham; os que não dependem do túnel seguem. Na
  volta, religam só esses, depois do primeiro sinal de vida do túnel ou de
  180 s (`resumed_at`; atividade anterior a ele não conta). Monitor do túnel
  ligado ou criado durante o corte é pausado antes das medições do ciclo
  (`hold_monitors`) e espera junto. Desligar um monitor à mão grava
  `next_run_at` nulo, e a volta respeita: esse não religa. As coletas SNMP e
  FDB sem monitor pulam o dispositivo cortado. `suspended_at`
  marca que os efeitos foram aplicados; divergiu do acesso, o ciclo seguinte
  termina o serviço. O vencimento entra na auditoria como ação do sistema.
- Os segredos do servidor ficam cifrados em repouso com XChaCha20-Poly1305,
  chave derivada de `ENCRYPTION_KEY` (`services/shared/crypto.rs`).
- A telemetria do túnel é lida do arquivo `<iface>.status` escrito pelo watcher
  — nunca por `docker exec`.
- A `wg0` sobe no namespace de rede do próprio container, então ICMP e SNMP na
  faixa do túnel saem direto do processo da API. `VPN_PROBE_EXTERNAL=true`
  habilita o arranjo externo — túnel em outro namespace, medido por um
  `vpn-probe` dedicado — e é o que reativa o registro do agente no boot e o
  aviso `pingOutsideTunnel`.
- O token de fallback `DEFAULT_VPN_PROBE_TOKEN` **não pode ser removido**: é ele
  que garante registro zero-config em Docker, e é a razão de `probes.token_hash`
  não ter índice único.

## 11. Segurança

- O JWT leva uma marca da senha: trocar a senha, desativar ou excluir o usuário
  encerra as sessões dele, com o SSE aberto incluído. Leva também a identidade
  da sessão (`sid`): quem troca a **própria** senha continua, com o token novo,
  e só as outras sessões caem (`session::announce_end_except`). Os streams da
  sessão que trocou também fecham, sem o aviso que desloga a tela: ela reconecta
  com o token novo, e quem tinha uma cópia do antigo é recusado.
- **Renovação da sessão** (`services/auth/session.rs`, `renewed_token`): passado
  um sétimo da validade (um dia, dos sete de `auth.jwt.expiration`), a resposta
  de qualquer requisição autenticada traz o token novo em `x-session-token`, com
  `Cache-Control: no-store`. Não há rota nem temporizador de renovação. O painel
  que só escuta o SSE é reconectado pela central uma vez por dia
  (`session::STREAM_LIFETIME`, o teto dos dois streams), e pedir o bilhete já o
  renova. **Sessão ociosa:** sem
  requisição nenhuma, vence sete dias depois da última renovação — entre seis e
  sete dias sem uso. **Limite total:** noventa dias depois do login (campo
  `auth_time`; token antigo conta da emissão) a sessão para de se renovar e
  termina quando o último token vence, no máximo sete dias depois. É o que
  impede um token copiado de valer para sempre. Trocar a própria senha recomeça
  o prazo. Conta desativada, senha trocada e papel inválido não renovam, nem o
  bilhete.
- **Token de antes do `sid`**: a identidade da sessão é derivada da conta e da
  validade dele (`session::session_id`), então a conexão aberta com ele e os
  tokens que o renovaram são a mesma sessão.
- **Ao atualizar de uma versão com `?token=`**: o token de login ia na URL do
  SSE, e um proxy na frente da central (Nginx, Traefik, túnel) pode tê-lo gravado
  no log. Quem tem um que grava a URL deve trocar o `JWT_SECRET` na atualização
  (`openssl rand -base64 64 | tr -d '\n'` no `.env` e recriar os containers):
  todos entram de novo uma vez, e nenhum token gravado vale mais. A
  `ENCRYPTION_KEY` **não** se troca. Abas abertas durante a atualização precisam
  ser recarregadas.
- **Streams no navegador**: o `EventSource` não manda cabeçalho, então a URL leva
  `?ticket=`, um bilhete de 30 s, cifrado com a `ENCRYPTION_KEY`, que só abre
  `GET …/stream` (`services/auth/stream_ticket.rs`). A tela pede um novo a cada
  conexão, inclusive nas reconexões com backoff. Qualquer processo da central o
  aceita; o **uso único é por processo**: com mais de um processo de API, ou
  após um reinício, ele pode ser repetido noutro até vencer. O app Android manda
  a sessão no cabeçalho e não usa bilhete. O `?token=` antigo não abre mais
  nada; `shared::stream_token` o tira da URL, com o bilhete, antes do log.
- **"Sair"** cancela o Web Push daquele navegador, nele e na central, cada um por
  si: sem rede, basta o navegador, e a central descarta a inscrição no próximo
  envio recusado. A saída local espera no máximo 3 s.
- Autenticação JWT; `JWT_SECRET` **precisa ser base64 válido** (HS512). Com um
  valor fora do base64 o servidor não sobe e diz como gerar outro.
- Tokens de probe guardados como `sha256`, revogáveis.
- Credenciais e chaves privadas cifradas em repouso com `ENCRYPTION_KEY`. Sem
  ela em produção o serviço **não sobe** — é intencional.
- As chaves de API da IA (OpenCode, OpenRouter, Google e Decisor) moram no JSON
  `ai.settings` de `system_settings`, cifradas em `<campo>Encrypted`
  (`netmonitor_core::ai::sealed_keys`). Só `settings::load` e `persist` as leem
  e gravam; à tela vai a máscara. Se a `ENCRYPTION_KEY` não abre uma delas, a
  configuração segue valendo, a tela pede para digitá-la de novo e o
  criptograma é mantido até lá. A conferência do boot (`secret_audit`) as inclui.
- No compose, a senha do banco, o `JWT_SECRET` e a `ENCRYPTION_KEY` são
  sorteados no primeiro boot pelo `netmonitor-init` (`docker/init-secrets.sh`)
  no volume `netmonitor-secrets`, ou gravados do `.env` quando definidos lá. A
  API os recebe por arquivo (`JWT_SECRET_FILE`, `ENCRYPTION_KEY_FILE`, lidos
  por `src/secret_files.rs` antes do boot; a senha pelo `PGPASSFILE`): nenhum
  segredo no ambiente do container.
- Validação em toda entrada; rate limit; timeout por operação; limite de
  concorrência.
- Isolamento por site: um probe só enxerga o site e as redes autorizadas.
- Nenhum comando arbitrário chega ao probe.
- Ping por socket ICMP `SOCK_DGRAM`, sem `CAP_NET_RAW` e sem `execFile('ping')`
  — ver [ADR 003](adr/003-icmp-dgram.md). O `sysctl net.ipv4.ping_group_range`
  no compose é o que habilita isso.
- Autorização por perfil centralizada no guarda das rotas de negócio:
  `admin` tem acesso total e gerencia usuários; `operator` lê e escreve os
  recursos operacionais; `viewer` possui somente leitura. Contas inativas são
  recusadas em toda requisição e o último administrador ativo é protegido.
- O socket Docker é opt-out (`DOCKER_ENABLED=false` mais remoção da
  montagem). Leitura de inventário não expõe valores de variáveis cujo nome
  indica senha, token, segredo, chave privada ou credencial. Controle da Engine
  e exportação de volumes exigem `admin` e geram auditoria.

## 11-A. O próprio NetMonitor como dispositivo

O servidor é um dispositivo de primeira classe: aparece na lista, tem monitores,
regras, métricas, eventos e logs pelos **mesmos** fluxos de qualquer roteador.
Nenhuma rota, tabela, store ou tela existe só para ele.

```text
coletor de saúde local (services/monitoring/health/)
        │
        ▼
monitor gerenciado `system_health`  (services/monitoring/managed.rs)
        │
        ▼
  process_result ──▶ monitor_results          (série da checagem)
        │        └─▶ metrics                  (série do dispositivo)
        │        └─▶ motor existente de alert_rules
        │                    │
        │                    ▼
        │                alert_events
        │
tracing da aplicação ──▶ LogQueue existente ──▶ writer em lote existente
                                                       │
                                                  device_logs
                                                       │
                                       API/SSE de logs existente
                                                       │
                                       /logs e aba Logs do dispositivo
```

**A identidade é `devices.system_key`**, coluna anulável com índice único
(`netmonitor`). Nunca por ID, nome, IP, site ou rede: o ID varia por instalação,
o nome é editável e os demais podem ser nulos.
`services::devices::system_device` garante a linha num `Initializer` — não em
`after_context`, porque as migrations do banco principal só convergem depois do
`create_context` — e publica o ID num cache de processo para os caminhos
quentes. Uma restauração de backup **invalida o cache e reexecuta o serviço**:
o `wipe` + recarga devolve as linhas com os IDs do arquivo, e um ID cacheado
passaria a apontar para outro equipamento.

**As duas séries, e por que não são a mesma.** `monitor_results` guarda o
desfecho de *uma checagem* (status, duração, latência) por 14 dias;
`metrics` guarda a grandeza contínua *do dispositivo* por 30. Latência e perda
de pacote ficam apenas na primeira: copiá-las a cada ciclo multiplicaria a
tabela de maior volume do sistema sem acrescentar informação. A lista fechada
do que vira série de dispositivo está em
`monitoring::result_processor::DEVICE_SERIES`.

**Os dois vocabulários.** `metrics.name` usa `cpu_usage`, `memory_usage`,
`storage_usage`, `load_average_1m`, `process_memory_bytes`, `uptime_seconds`,
`inBps`, `outBps`. `condition.field` (a regra de alerta) usa camelCase:
`cpuUsagePercent`, `memoryUsedPercent`, `storageUsedPercent`, `loadAverage1m`.
O `METRIC_FIELD_MAP` de `alerts/datasets/monitor_result.rs` é o **único** ponto
de tradução. As chaves atravessam para o frontend por `ts-rs`
(`dtos/alerts.rs` → `bindings/AlertField.ts`), então renomear um campo no Rust
quebra o `typecheck` do frontend em vez de apagar um rótulo em silêncio.

**As capacidades governam a tela.** `GET /api/devices/{id}/capabilities`
(`services/devices/capabilities.rs`) responde o que existe para aquele
dispositivo, e a mesma projeção decide **abas e botões**. Toda capacidade nasce
de evidência persistida — uma interface inventariada, uma métrica gravada, um
evento registrado. `devices.snmp_enabled` é intenção de cadastro, não prova de
conexão: o estado "configurado, mas ainda não conectado" vira uma ação na Visão
Geral, não uma aba vazia.

**Retenção: uma disputa aceita, de propósito.** `retention::prune` corta o banco
de logs por idade *e* por tamanho (4 GB, mais antigo primeiro). Com o log da
aplicação gravando em `device_logs`, ele **disputa esse orçamento** com o syslog
do parque: um `DEBUG` ligado empurra log de roteador para fora, e vice-versa. A
decisão é aceitar a disputa — cota por origem custaria mais complexidade do que
resolve. Quem precisar de mais espaço para o syslog abaixa o nível do
`config.logger`; a coluna `device_logs.source` permite medir a proporção antes
de decidir.

**Memória dos históricos é limitada pela cardinalidade da resposta.** A coleta
SNMP consulta o último contador de cada `(interface, série)` por lookup indexado,
sem materializar o passado. Séries para gráficos percorrem cursores e mantêm
somente acumuladores fixos; o histórico DNS entrega no máximo 720 pontos por
série. O rollup de `monitor_results` agrega no banco em janelas de até sete dias
por ciclo e a escuta relê no máximo 1000 linhas do outbox depois de uma
queda. O
compose e o padrão do YAML usam `DB_MAX_CONNECTIONS=10`: o PostgreSQL atende
escritas em paralelo.

## 11-B. Agentes remotos

Um agente (`netmonitor-agent`, [ADR 011](adr/011-agente-remoto.md)) é uma
linha de `probes` com `configuration.role = "agent"`, opcionalmente vinculada ao
dispositivo que o hospeda (`probes.device_id`, normalmente o peer da VPN). É um
segundo binário do pacote raiz: não sobe o Loco nem abre banco e reaproveita o
protocolo (`agent-protocol`), o runtime do agente (`nucleo`:
`services/agent_runtime`), os checkers (`run_monitor_with`, com o monitor de
container registrado) e a telemetria. O que é de área chega montado pelo
binário (`AgentHost`): os comandos Docker e o Docker do host (`servers`), a
descoberta, o equipamento e a vazão (`network`).

**Canal.** O agente abre `GET /api/agents/connect` (WebSocket, `X-Probe-Token`)
e nunca escuta porta. Tudo que atravessa é um `Envelope` JSON
(crate `agent-protocol`): `Request` → `Chunk`* → `Response`, `Cancel`,
`Event` espontâneo e efêmero (snapshots ao vivo) e `Delivery` → `DeliveryAck`
para o que não pode se perder (ver "Entrega confirmada"). Os comandos Docker formam um enum fechado, cada um com a
sua permissão. `services/agents/connection.rs` e
`services/agent_runtime/session.rs` falam texto por canais — o controller só
faz a ponte com o socket, e os testes ligam as duas pontas em memória.

**Enrollment e autenticação.** O cadastro emite um código `nma_…` de uso único
(cofre em memória, 15 min, o mesmo `EphemeralSecretStore` da VPN), trocado em
`POST /api/agents/enroll` pelo token de longa duração; o banco guarda só o
hash. O canal recusa o `DEFAULT_VPN_PROBE_TOKEN` para qualquer probe que não
seja o `vpn-probe` e, com o dispositivo vinculado em modo `vpn`, exige que a
conexão venha do IP do túnel.

**Política local.** `AGENT_ALLOW` no servidor remoto (`read`, `lifecycle`,
`update`, `compose`, `monitor`, `discovery`, `device_io`, `database`,
`volume_export`, `throughput`, `deploy`, `build`, `migrate`, `runner`) é aplicada pelo
agente a cada pedido; a central
só a usa para não oferecer o que seria recusado. `throughput` (ADR 015 §6)
deixa o agente dirigir um teste de vazão — só como cliente, sem abrir porta —
até um equipamento da rede dele; amostras chegam em `Chunk` e a central as
consome pelo `AgentDriver` (`services/agents/throughput.rs`).

**Docker por host.** `crates/servers/src/docker/source.rs` (`DockerEngine`)
e `maintenance.rs` (`DockerMaintenance`) são as fontes; `hosts.rs` resolve
`agent-<id>` para `AgentEngine` (RPC pelo hub do `core`). As rotas existem em
`/api/docker/hosts` e `/api/docker/hosts/{host}/...`. Pull, atualização (recreate com rollback) e
compose respondem `202` e relatam progresso em `docker:operation`; logs em
follow chegam como `docker:log`. O CLI `docker compose` só roda no agente.

**Migração entre servidores** ([ADR 026](adr/026-mover-projeto-entre-servidores.md),
`crates/servers/src/docker/transfers/`). A central reconstrói o compose do
destino pela Engine da origem (`synthesis.rs`, puro: só o que difere da
imagem, variáveis num `.env` editável) e confere os dois lados
(`plan.rs`). Depois retransmite os bytes **origem → central → destino**, cada
perna pela ponte do seu agente (`VolumeExport` → `VolumeImport`, `ImageSave`
→ `ImageImport`), com SHA-256 conferido. O destino sobe pelo `StackDeploy`
com `StackSource::Inline`. No modo Mover, a origem para (política de
reinício `no` antes do `stop`). Qualquer falha a devolve, e **cancelar**
(`cancel.rs`, `POST /{id}/abort`) é o operador pedindo a mesma devolução: o
pedido fica gravado na etapa (`cancelling`) e sobrevive a um reinício. Depois do
destino no ar, o operador decide:
- derrubar a origem, que fica guardada (7 dias ou até limpar);
- manter as duas;
- desfazer;
- remover de vez, digitando o nome.

Ele também aponta para o destino os monitores de container e o alvo do deploy
contínuo. O andamento vai por `docker:transfer`/`docker:transfer-log`, e o
compose e o `.env` ficam cifrados em `docker_transfers`. A migração pode ser
**agendada** (a rotina do líder confere de novo no horário e espera até 30
min) e, no modo Mover, usar o **`rsync` em duas passadas** (protocolo 9:
auxiliares `netmonitor-rsync` sem rede nos dois hosts, ligados pelas pontes;
a imagem vem da central). A IA consulta e decide sobre a origem
(`get_docker_transfers`, `docker_transfer_action`, sempre confirmada).

**Runners do GitHub** ([ADR 029](adr/029-runners-github-pelo-agente.md),
`crates/servers/src/ci_runners/` e `docker/ci_runners/`). A central gera uma
configuração JIT de uso único pelo GitHub App (`Scope::Runners`,
`administration: write`, limitada ao repositório) e comanda o agente pelas
operações fechadas `DockerCall::Runner*` (protocolo 10, permissão `runner`
fora do padrão). Cada runner sobe como container efêmero (`AutoRemove`) na rede
isolada `netmonitor-runners` (sem ICC, sem `docker.sock`, sem bind do host e
sem privilégio), com imagem restrita a `AGENT_RUNNER_IMAGES`, limites
operacionais por servidor configurados na central (`ci_runner_hosts`, com teto
geral de runners simultâneos e tetos opcionais de CPU/memória por runner) e
teto rígido local opcional no ambiente do agente (`AGENT_RUNNER_MAX/CPUS/MEMORY`,
padrão 32 quando omitido). A configuração JIT vai apenas como `Secret` em
`ACTIONS_RUNNER_INPUT_JITCONFIG` (redigido por `is_sensitive_name`). O
`RunnerSupervisor` (no `shared_store`, rodando só no líder) reconcilia pools em
`ci_runner_pools`/`ci_runners`, respeita o orçamento de cada servidor, acompanha
a saída por `RunnerWait` (idempotente) e publica snapshots nos tópicos SSE
`deploys:runner-pool` e `deploys:runner-host` sem polling; repositórios públicos
exigem política de PR de fork em `all_external_contributors`, termo auditado e
cache desabilitado.

**Limpeza do resíduo de projeto** ([ADR 032](adr/032-limpar-residuo-de-projeto.md),
`crates/servers/src/docker/project_prune/`). As regras são puras (`plan`): a
pasta, os arquivos compose e os de ambiente vêm das labels que o Compose grava
nos containers; fica o compose, o ambiente, a origem dos bind mounts e o que o
compose cita (fora do `build:`), e sai o resto. O agente lê e remove por um
auxiliar sem rede (`helper`, imagem `netmonitor-rsync`, só a pasta montada,
scripts fixos) sob a permissão `cleanup` (`DockerCall::ProjectPrunePlan`/
`ProjectPrune`, protocolo 12) e só executa a prévia aprovada (token); a
central (`service`) entrega a imagem, soma o que só o banco sabe (deploy
contínuo, imagem `local_only`, migração em curso) e confere o nome digitado. A
limpeza roda em segundo plano (`jobs`): o pedido volta com `202` e o andamento e
o resultado vão pelo snapshot `docker:project-prune`, um por projeto.

**Atualização de imagens** ([ADR 030](adr/030-atualizacao-de-imagens.md),
`crates/servers/src/image_updates/`). A central detecta imagens pendentes num
verificador compartilhado no líder (`verificador_de_imagens`), listando
containers e imagens pelo agente apenas com `read` e comparando `RepoDigests`
com `HEAD /v2/<repo>/manifests/<tag>` (cache e limite por registry no
`governor` em `shared_store`; registry próprio resolvido direto no banco via
`catalog::resolve`). O agente não ganha permissão nova: executa o recreate com
healthcheck e rollback pela operação fechada `DockerCall::UpdateContainer`
(protocolo 11, permissão `update`), recebendo credenciais de registry apenas no
pull em `X-Registry-Auth` (escolhidas só em `deploys::access`) e suportando
reversão (`revertTo`) quando a imagem anterior ainda está no host. Políticas
(`off`/`notify`/`auto_ci`/`auto` em `image_update_policies`, `image_update_checks`
e `image_update_runs`) respeitam a label soberana `com.netmonitor.update=disabled`
e excluem containers protegidos e projetos de deploy; atualizações automáticas
disparam via hook OIDC (`POST /api/deploy-hooks/github/images`) ou push no
registry próprio (inclusive para containers que citam a imagem por um nome antigo
dele, [ADR 022](adr/022-registry-proprio.md)), com estado publicado no SSE `docker:updates` e linhas ao vivo
em `docker:operation`.

**Tempo real e histórico.** Com assinante SSE, a central pede snapshots ao
vivo (`SetLive`) e os republica como `docker:snapshot`/`docker:inventory` com
`hostKey`; o último de cada host é reenviado a quem assina depois
(`EventBus::publish_snapshot`). Sem assinante, o agente só manda o rollup de
1 minuto (`agent-protocol::telemetry`), gravado pela central no histórico do
núcleo (`netmonitor_core::telemetry::store`).
As tabelas `host_metrics_1m` e `container_metrics_1m` seguem
`RETENTION_METRICS_DAYS`.

**Entrega confirmada** (protocolo 13, adendo do
[ADR 011](adr/011-agente-remoto.md)). Rollups e resultados de monitor e de
varredura ficam no buffer do agente (`agent_runtime/outbox.rs`, em disco, até
`AGENT_OUTBOX_MAX` eventos e 64 MiB; acima disso saem os mais antigos, com aviso
no log do agente) até a central confirmar. Ela grava em ordem, fora do laço do
WebSocket (`services/agents/delivery.rs`), e só então manda `DeliveryAck { seq }`,
que vale por tudo até `seq`. Na reconexão o agente reenvia o que não foi
confirmado, com a mesma identidade (`id` do envelope); a central reconhece a
repetição pela memória das últimas entregas (`DeliveryLedger`) e, se reiniciou no
meio, pela chave natural de cada tipo no banco. No máximo 32 eventos (ou 512 KiB)
ficam em voo, para o reenvio não atrasar respostas nem pontes.

**Tarefas do probe.** O pump (`services/agents/background.rs`) entrega pelo
canal o que o agendador enfileirou em `probe_tasks`/`discovery_runs`. A fila
continua no banco; o polling HTTP, o registrador do `vpn-probe` e o fallback
local do agendador permanecem (AGENTS §6). O resultado volta pela
entrega confirmada, com o canal de pé ou na reconexão.

## 11-C. Decisor — escolhas rápidas sem LLM

> Plano de treinamento da identificação de dispositivos, com o diagnóstico de
> um caso real: [laya-treinamento.md](laya-treinamento.md) (escrito quando o
> Decisor se chamava Laya, o nome da família de modelos que ele usava).

O Decisor consulta um **modelo de decisão** — um classificador que não gera
texto. Ele roda no container opcional `ollaya` (que sobe com o
`docker compose up`; o peso depende do modelo e a tela avisa ao ligar), num
Ollaya em outra máquina ou num serviço na nuvem (TypeSafe, OpenRouter,
Cloudflare, OpenAI; ver `providers.rs`). O padrão é o
`netmonitor/decima-network:v11`: o `decima:small` ajustado nas decisões do
NetMonitor (projeto Laya-tuning), com 93% no benchmark delas e 0,6 s por
decisão em CPU (medida na v9, o mesmo grafo com outros pesos). Ele não está no
registro do Ollaya: vem no pacote `docker/ollaya-models/` e o serviço
`ollaya-models` do compose o instala no volume do Ollaya a cada `up` (sha256
conferido, manifesto por último). A tela oferece só os modelos medidos no
benchmark das decisões do NetMonitor — hoje a v11, o `kev:0.8b` e o
`decider:0.8b` — e todo número dela (nota, p95, tempo sugerido por pergunta)
sai desse benchmark (`decisions_benchmark.rs`, snapshot gerado pelo Laya-tuning
e mostrado na página "Benchmark dos modelos", `GET /api/ai/decider/benchmark`);
nada de número publicado por fora. A lista abre no recomendado e segue pela
nota. Responde perguntas
tipadas — sim/não,
escolha, escala — sobre um texto, em dezenas de milissegundos, com
probabilidade calibrada. O sistema o consulta onde uma heurística lia texto sem
saber o quanto estava certa. **Ele só sugere**: toda decisão fica visível com a
confiança, e quem aplica é o operador. Desligado ou fora do ar, tudo segue como
antes.

```text
crates/assistant/src/decider/
  config.rs         chave mestra, provedor, chave de acesso, uma chave por frente (features)
  providers.rs      presets: Ollaya, TypeSafe, OpenRouter, Cloudflare, OpenAI, Outro
  protocols.rs      os formatos de API (Ollaya, System One, Cloudflare, OpenAI, OpenRouter)
  client.rs         HTTP dos provedores (um reqwest::Client por processo)
  catalog.rs        fichas dos modelos medidos, na ordem da recomendação
  decisions_benchmark.rs  nota e latência no benchmark das decisões (Laya-tuning)
  decision.rs       trait Decision: perguntas + leitura das respostas
  runtime.rs        DeciderRuntime: cache da config, filas, disjuntor
  suggestion.rs     DeciderSuggestion { value, confidence 0–100, model }
  tool_routing.rs   chat: quais grupos de ferramentas vão ao LLM
  action_review.rs  modo automático: a ação de risco médio parece perigosa?
  decisions/        device_identity · interfaces · log_category · incident_triage
```

**Duas filas.** `Lane::Interactive` (chat, identificar dispositivo, sugerir
interfaces) passa direto; `Lane::Background` (descoberta, logs, triagem) entra
um por vez num semáforo e respeita um disjuntor (3 falhas seguidas → 60 s sem
consultar). O Ollaya em CPU faz uma inferência por vez; um lote de logs não pode
empurrar o chat além do tempo limite. O disjuntor avisa ao abrir e ao fechar, e
só: os logs da aplicação viram linhas de log (`syslog::app_layer`), e avisar a
cada falha encheria o banco com o próprio aviso.

| Frente | Onde entra | Quando consulta | Onde a sugestão aparece |
|---|---|---|---|
| Ferramentas do chat | `harness/agent.rs`, junto da janela de contexto | cada pergunta | invisível: escolhe os grupos que vão ao chat (núcleo e o que foi marcado com `@` sempre vão); sem Decisor no ar, vai o catálogo inteiro; com modelo treinado com as ferramentas do NetMonitor, não consulta (ver abaixo) |
| Identificação | `discovery/decider_identity.rs`, depois de gravar a execução | host `unknown`/`web_device` ou sem sistema | chip na Descoberta (pelo snapshot `discovery:scan`) e no cadastro (`/devices/identify`) |
| Interfaces | `snmp/decider_interfaces.rs` (`POST /api/snmp/interfaces/suggestions`) | ao mostrar a lista de interfaces | "Uplink sugerido", "Vale monitorar", "Selecionar sugeridas" |
| Eventos de log | `syslog/categorizer.rs`, worker fora do caminho quente | uma vez por **padrão** novo (não por linha) | chip e filtro em `/logs`; "Criar alerta" abre o catálogo |
| Triagem proativa | `proactive/triage.rs`, antes do teto por hora | cada alerta que abriria resumo | "Resumo pulado pelo Decisor" + "Gerar resumo agora" |

**Modelo treinado com as ferramentas do NetMonitor.** A família
`lfm3-netmonitor` (`netmonitor_trained` em `RECOMMENDED_MODELS`, `ollama.rs`)
conhece o catálogo e o `load_tools`: com ela o chat **não** consulta o Decisor
para escolher ferramentas e manda o prompt enxuto — núcleo, o que foi marcado
com `@` e o catálogo `FERRAMENTAS SOB DEMANDA` no prompt de sistema. O resto
chega pelo `load_tools` ou pela chamada direta pelo nome. Quem decide é
`AiSettings::is_netmonitor_trained`: `ollama_netmonitor_trained` `None` detecta
pela família do modelo (`ollama::is_known_netmonitor_trained`, qualquer tag ou
quantização); `Some` é a chave da tela, para um modelo que a pessoa ajustou, e
volta a `None` ao trocar de modelo. Só vale no Ollama. A **revisão das ações**
(`approval::decide` com o `ActionReviewer`) e as frentes de fundo do Decisor
não mudam: a ação de risco médio no automático continua passando pelo Decisor.

**Modelo frio** (só no Ollaya; na nuvem o modelo está sempre pronto). Tirar o
modelo do disco leva de segundos a minutos; o "tempo máximo por pergunta" vale
só para a inferência, e carregar tem prazo próprio (`catalog::load_timeout`,
30 s por GB, de 2 a 15 minutos). O runtime consulta `/api/ps` (resultado
guardado por 20 s) e, com o modelo fora da memória, carrega um por vez
(`/api/decide` sem `state`) publicando `decider:model_state` (`loading` → `ready`
/ `failed`) pelo SSE. Por fila: `OnDemand` (o teste da tela, sugerir
interfaces) e `Background` esperam o carregamento; `Interactive` (chat,
identificar) não espera — dispara o carregamento e segue sem o Decisor naquela
vez. Ligar o Decisor ao salvar já aquece o modelo.

**Logs.** O escritor calcula o padrão da mensagem (`syslog::template`: números,
IPs e MACs viram `#`) e grava a chave em `device_logs.template_hash`; padrão
inédito vai por `try_send` a uma fila de 256 — cheia, descarta e tenta na
próxima aparição. O worker grava o padrão em `log_templates` **mesmo sem Decisor**
e, a cada minuto, classifica o que ficou sem categoria. A correção do operador
(`user_category`) vence o palpite e nunca é sobrescrita. Só linhas de syslog
ganham padrão — classificar o log da própria aplicação realimentaria o laço.

## 11-D. Chat offline — o Ollama do compose

O chat da IA pode rodar sem internet num **Ollama desta máquina**: o serviço
`ollama` do compose sobe junto e vazio, e o modelo se instala em
Configurações → IA → Ollama (o instalador mostra o progresso; os recomendados
saem de `ollama.rs`). A API fala com ele em `http://ollama:11434/v1` (protocolo
OpenAI, o mesmo driver dos provedores na nuvem).

- **Achar o servidor.** O Ollama e o Ollaya usam a mesma procura
  (`crates/assistant/src/local_server.rs`): enquanto a URL da tela apontar para esta
  máquina — o nome do serviço, o loopback ou o host do Docker —, a API tenta a
  URL da tela, a variável da instalação (`OLLAMA_URL`/`OLLAYA_URL`, que o
  `docker-compose.host.yml` define), o nome do serviço, `127.0.0.1` e
  `host.docker.internal`, e lembra o achado por 5 min. A URL de outra máquina
  nunca é trocada. Quem conversa pede o driver por `drivers::connect`, que faz
  a procura; `create_driver` só monta.
- **Janela de contexto.** O `/v1` do Ollama ignora o `num_ctx` do pedido: a
  janela que vale é a `OLLAMA_CONTEXT_LENGTH` do serviço (16.384, a padrão da
  tela). Sem ela o Ollama usa a dele (4.096 com pouca VRAM) e corta o prompt em
  silêncio — as ferramentas somem.
  O campo "Janela de contexto (num_ctx)" acompanha o modelo escolhido: vale a
  janela nativa dele — a da tabela `RECOMMENDED_MODELS` (`context_length`, em
  tokens) ou, para o instalado, a `*.context_length` do `/api/show` (que vale
  mais que a tabela) — e, sem nenhuma das duas, a recomendada (16.384, a mesma
  `OLLAMA_CONTEXT_LENGTH` padrão). A lista só oferece degraus que cabem no
  modelo; o valor salvo só muda quando se troca de modelo
  (`aiProviders.ts`: `ollamaNumCtxFor`/`ollamaNumCtxOptions`). Como o `/v1`
  não obedece o `num_ctx`, o chat nunca conta com mais janela do que a do
  modelo carregado (`/api/ps`) nem que o máximo do modelo
  (`ollama_effective_window`).
- **Raciocínio.** "Raciocinar antes de responder" (`ollama_reasoning`) vem
  desligado: o driver envia `reasoning_effort: none`. Ligado, nada é enviado
  (o modelo pensa) e o `max_tokens` sobe para no mínimo 4.096, porque o
  raciocínio conta no teto (`ollama::reasoning_effort`, `min_output_tokens`).
- **Contrato do chat.** `backend/contracts/ai_chat.json` é o chat como o modelo
  o vê — os dois prompts de sistema, o bloco `<contexto>`, o núcleo, o
  `load_tools` e os grupos sob demanda —, gerado pelo `cargo test`
  (`harness/contract.rs`), como os bindings. O Laya-tuning o lê para medir
  modelos de chat fora daqui (benchmark de chat offline) e o `chat sync` de lá
  acusa quando ele muda.

## 11-E. Pesquisa web da IA (`web_search`)

A IA pesquisa na web pela **própria central** — erro de fabricante, bug de
firmware, CVE —, no chat e nas rotinas sem tela (resumo de incidente, resumo
periódico, tarefas agendadas). É uma consulta (`ToolKind::Passive`): resolve na
mesma rodada do agente, sem devolver a vez a ninguém. Detalhes em
[pesquisa_web_ia_frontend.md](pesquisa_web_ia_frontend.md).

- **Peças.** `crates/assistant/src/tools.rs` só traz o contrato; a regra fica em
  `crates/assistant/src/web_search/`: `query.rs` (limpeza do termo e do site),
  `providers/` (um `SearchProvider` por fonte: DuckDuckGo HTML, SearXNG e NVD),
  `untrusted.rs` (o que volta vira texto puro), `cache.rs` (1 h em memória) e
  `mod.rs` (o `WebSearchService` que junta tudo).
- **Nada interno sai.** IP interno, MAC, credencial, e-mail e chave saem do
  termo antes de qualquer requisição; o resultado diz o que saiu (`redacted`).
  A central nunca abre os links dos resultados — repassa título, url e trecho —,
  então a pesquisa não serve de ponte para um endereço interno.
- **Conteúdo externo é dado.** Sem HTML, caracteres invisíveis e marcadores de
  papel ou de ferramenta; a descrição pede à IA que cite a url e não siga
  instruções dos trechos. As confirmações do agente valem de qualquer forma.
- **Sem internet.** Prazo de 5 s por fonte; sem rota, a central responde "sem
  internet" na hora por 2 min, e a IA segue com os dados do NetMonitor.
- **Configuração** (variáveis, não tela): `AI_WEB_SEARCH=off` tira a ferramenta
  de todo catálogo; `AI_WEB_SEARCH_URL` troca o DuckDuckGo por um SearXNG — e
  aí as pesquisas gerais não saem para buscador público. CVEs vêm do NVD.

## 11-F. Áreas do produto

Decididas no [ADR 017](adr/017-arquitetura-modular.md). Quatro áreas: Núcleo
(sempre ligado), Rede, Servidores e VPN. O estado mora em `system_settings`
(chave `areas`, ausente = tudo ligado) e é lido por `netmonitor_core::areas`.

| Peça | Onde | Efeito da área desligada |
| :--- | :--- | :--- |
| Estado, validação, publicação | `crates/core/src/areas/` | `areas:updated` no SSE, também no snapshot de quem conecta |
| O que cada área sabe de si (evidência, consequências, bloqueio) | `AreaPolicy` no crate da área (`netmonitor_network::NetworkPolicy`, `netmonitor_servers::ServersPolicy`, `netmonitor_vpn::VpnPolicy`); registro em `src/registries.rs` | VPN com servidor ativo não desliga (409) |
| API | `controllers/areas.rs`, `POST /api/settings/onboarding/intent` | só admin muda; auditado |
| Ferramentas da IA | `AiToolHandler` (`netmonitor_core::ai::tools`) com `area()`; cada área contribui as suas (`netmonitor_servers::ai_tools`, `netmonitor_vpn::ai_tools`, `netmonitor_network::{plugins,topology,discovery}::ai_tools`) e o catálogo, na ordem da IA, é montado em `src/registries.rs`; `ToolPolicy::with_areas` filtra | saem do chat, das rotinas e das tarefas; tarefa agendada vira `skipped` |
| Rotinas | `discovery::queue`, `maintenance_runner`, `agents::background`, `network_wifi::live` | varredura, enlaces agendados e leitura do Wi-Fi em segundo plano pausados; snapshot Docker só com Servidores ligada **e** alguma aba com `?interest=docker`; leitura contínua do Mapa Wi-Fi só com Rede ligada **e** alguma aba com `?interest=wifi` |
| Datasets de alerta | `AlertDataset` (`netmonitor_core::alerts::contracts`: `eventType`, fatos, mensagem, recuperação), implementado pelo cliente Wi-Fi vigiado (`netmonitor_network::wifi::wifi_client`) e pelo túnel (`netmonitor_vpn::alerts::vpn_peer`); `AlertEvaluationContext::of` monta o contexto e o `CentralServices` da área (`evaluate_alert`) o entrega ao motor do Núcleo | seguem a rotina que os observa: o vigia do Wi-Fi pausa com a Rede desligada; a VPN com servidor ativo não desliga |
| Monitores e alertas | `MonitorChecker` (`netmonitor_core::monitoring`): o monitor `snmp` é da Rede (`SnmpMonitor`) e o `container`, de Servidores; entram pelo registro, na central e no agente | **continuam** (monitor nunca para pela área); modelos de regra da área somem do catálogo |
| SPA | `frontend/src/areas/`, `router/areaGuard.ts`, `AreaOffPage.vue` | menu, rotas, cards e handlers SSE da área saem; link profundo mostra "Área desligada" |

A fronteira de código entre as áreas é verificada pelo compilador: cada área
e o Núcleo (`crates/nucleo`) só dependem de `core` e `agent-protocol`, e só o
ponto de montagem conhece todas (ver §4). `tests/conventions/architecture.rs`
guarda o que o compilador não vê — os manifestos, o ponto de montagem e um
consumidor por área —, sem lista de exceções. O que uma área pede ao
resto da central chega por um único trait da área, implementado em
`src/registries.rs` e guardado no `shared_store`: a VPN pede o motor de alertas,
a apresentação de dispositivo e os endereços da central
(`netmonitor_vpn::central::CentralServices`); a Rede, o motor de alertas (estado
de interface, cliente Wi-Fi vigiado), os endereços da central, a identificação
de dispositivo, a porta publicada da API e a leitura da IA para a revisão de
plugin (`netmonitor_network::central::CentralServices`).

**Comandos das áreas aos agentes (Fase 9).** O enum dos comandos continua
fechado no `agent-protocol` e a política local (`AGENT_ALLOW`) continua
aplicada pelo executor do agente antes de qualquer efeito; quem atende o
comando de uma área é o crate dela:

| Ponto | Onde mora | Quem implementa | Registro |
| :--- | :--- | :--- | :--- |
| `AgentCommandHandler` (executa no host do agente: `Discovery`, `DeviceIo`, `Throughput`) | `netmonitor_core::agents::command` | `netmonitor_network::agent_commands` | `src/registries.rs::agent_command_handlers`, usado pelo `LocalExecutor` |
| `AgentCommandDispatcher` (entrega na central o trabalho pendente ao agente conectado: a varredura) | `netmonitor_core::agents::command` | `netmonitor_network::discovery::remote::DiscoveryDispatch` | `src/registries.rs::agent_command_dispatchers`, no `shared_store` pelo `after_context`; chamado pelo pump de `agents::background` |

**Pontos de extensão da IA (Fase 8).** O assistente não importa área:

| Ponto | Onde mora | Quem implementa | Registro |
| :--- | :--- | :--- | :--- |
| `Classifier` (palpite onde a heurística ficou em dúvida: identificação de dispositivo, interfaces do SNMP, categoria de log) | `netmonitor_core::classifier` | `netmonitor_assistant::DeciderClassifier`; o padrão é a `HeuristicClassifier` (nenhum palpite, fica a heurística de quem chama) | `src/registries.rs::classifier`, instalado no `shared_store` pelo `after_context` |
| `AiToolHandler` (+ `ToolPolicy`, `ToolArgs`, risco, gráfico) | `netmonitor_core::ai` | o núcleo (`services/ai_tools`), cada área e o assistente (`web_search`) | `src/registries.rs::ai_tool_catalog`, instalado por `install_catalog` no `after_context` |
| `GrepSource` (fonte do `grep`) e `PlatformSection` (seção do `get_platform_status`) | `netmonitor_core::ai::{grep, platform}` | a fonte `docker` (Servidores); as seções `vpn` (VPN) e `discovery` (Rede) | montadas com a ferramenta no catálogo |
| `CentralServices` do assistente (Web Push, canais de notificação, inibição dos alertas, plugins de dispositivo, Docker das marcações) | `netmonitor_assistant::central` | `src/registries.rs` | `shared_store`, pelo `after_context` |

O `backend/contracts/ai_chat.json` (prompt e ferramentas como o modelo os vê) é
gerado pelo teste do catálogo em `src/registries/ai_catalog_tests.rs`, onde
todas as áreas estão montadas.

## 12. O que não existe

Registrar o que **não** foi construído evita que alguém procure por uma peça
ausente achando que ela está escondida:

- **Não há worker nem fila externa.** Não existe Redis, BullMQ ou equivalente.
  O scheduler executa diretamente lotes limitados de monitores, com concorrência
  máxima de 16, e a fila dos probes é a tabela `probe_tasks`. O discovery local
  é uma task Tokio no mesmo processo, não um worker. Não há nenhum worker
  registrado em `connect_workers`, e o `start` roda **sem**
  `--server-and-worker`.
- **O backpressure é local e limitado**: cada ciclo recolhe até 50 monitores e
  executa até 16 ao mesmo tempo; atrasos além desse lote ficam representados por
  `next_run_at` no banco para os ciclos seguintes.
- **Não há rollup da tabela `metrics`.** Seus contadores SNMP/VPN continuam com
  retenção por descarte no `data_pruner`; os resultados de monitoramento da
  tabela `monitor_results` têm rollup horário em `monitor_results_hourly`.
- **Não há segundo pipeline de log dentro do processo.** O log da aplicação usa
  a mesma fila limitada, o mesmo escritor em lote e o mesmo barramento do
  syslog; a camada de `tracing` (`syslog/app_layer.rs`) só monta o
  `PendingLog`. Não existe `runtime_logs`, `runtime_metrics` nem
  `/api/runtime/*`.
- **Não há observador externo do processo.** Um processo parado não consegue
  alertar sobre si: monitorar a queda total do NetMonitor exigiria um segundo
  agente, e isso está fora de escopo.
- **Área não é controle de acesso nem desinstalação.** A API continua montada
  com a área desligada, quem autoriza é o papel, e nenhum dado é apagado
  ([§11-F](#11-f-áreas-do-produto)).

## 13. Decisões registradas

O índice das decisões, com o status de cada uma, é o
[`adr/README.md`](adr/README.md).

## 14. Configuração

A configuração viva está em `backend/config/{development,test,production}.yaml`.
O `.env` só preenche os `get_env(...)` desses arquivos e as substituições do
compose — [`.env.example`](../.env.example) lista todas as variáveis lidas, e só
elas. O banco é apontado por **`DATABASE_URL`**, uma URL única.

Interface web e API dividem a porta configurada por `APP_PORT` em produção. Na
bridge, `APP_EXTERNAL_PORT` escolhe a porta publicada; no modo host, `APP_PORT`
é acessada diretamente. Em desenvolvimento o Vite serve a SPA na 5173 e faz
proxy de `/api` para a 3333.
