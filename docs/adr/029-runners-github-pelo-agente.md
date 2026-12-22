# ADR 029 — Runners self-hosted do GitHub provisionados pelo agente

## Status

**Aceito** (2026-12-05). Estende o [ADR 011](011-agente-remoto.md) (agente remoto só de saída e política local soberana), o [ADR 014](014-docker-local-pelo-agente.md) (Docker de todo host pelo agente), o [ADR 021](021-deploy-continuo-pelo-agente.md) (GitHub App da central), o [ADR 023](023-compilacao-no-servidor.md) (container isolado com limites locais), o [ADR 025](025-varios-processos-lider-e-notify.md) (rotina só no líder + `LISTEN`/`NOTIFY`) e o [ADR 028](028-hexagonal-onde-sim-onde-nao.md) (estado de processo no `shared_store`, decisão pura com `now`).

Decisões de produto aprovadas para a v1:

1. **Agente local da central**: `runner` fica **fora** do padrão (`LOCAL_AGENT_ALLOW` e `Policy::default()`); executar workflows ao lado da central exige habilitação explícita no host.
2. **Repositório público**: permitido **apenas** com salvaguardas obrigatórias (política de aprovação de PR de fork em `all_external_contributors` + termo auditado + container efêmero/isolado + cache entre jobs recusado).
3. **Docker dentro dos jobs**: fora da v1 (`test-postgres`, `docker-build` e `agent-image` permanecem no GitHub-hosted).
4. **Escala**: quantidade fixa de runners prontos por pool (padrão `1`), sem depender de webhook público.
5. **Escopo**: por repositório na v1 (runners de organização ficam para a v2).
6. **Chaveamento nos workflows**: variável de repositório `NETMONITOR_RUNNER_LABELS` gerenciada manualmente na v1.
7. **Imagem**: imagem oficial pinada na v1, com lista local `AGENT_RUNNER_IMAGES` já pronta para imagens próprias na v2.

## Contexto

Workflows de CI do projeto (`rustfmt`, `clippy`, `test-sqlite`, `frontend` e a compilação do APK Android) consomem minutos do GitHub-hosted. O NetMonitor já gerencia servidores com Docker por meio de agentes autenticados ([ADR 011](011-agente-remoto.md)) e já integra com o GitHub via GitHub App próprio da central ([ADR 021](021-deploy-continuo-pelo-agente.md)).

Provisionar runners self-hosted manualmente exige abrir SSH em cada servidor, gerar tokens no GitHub, manter serviços `systemd`, limpar restos entre jobs e acompanhar se o runner caiu. Ao mesmo tempo, colocar runners sob gestão da central não pode enfraquecer nenhuma fronteira do `AGENTS.md` §7:

- a central nunca executa `docker` nem monta `docker.sock`;
- o agente nunca abre porta de escuta e sua política local (`AGENT_ALLOW`) é soberana;
- segredos do GitHub App nunca saem da central;
- em repositório público, PRs de forks não confiáveis podem tentar executar código arbitrário nos runners.

## Decisão

### 1. Configuração JIT na central em vez de `registration-token`

A central gera uma configuração **Just-In-Time (JIT)** chamando `POST /repos/{owner}/{repo}/actions/runners/generate-jitconfig` com um token de instalação efêmero (1 h), restrito ao único repositório do pool e exclusivamente à permissão `administration: write` (`Scope::Runners`, sempre via GitHub App — nunca token pessoal).

- O token de registro reutilizável (`registration-token`) nunca é criado.
- A configuração JIT é de **uso único**, já efêmera e com nome, rótulos e grupo fixados pela central.
- Ela viaja pelo protocolo como `Secret` (`Debug` mascarado), entra **somente** na variável `ACTIONS_RUNNER_INPUT_JITCONFIG` do corpo JSON de criação do container na Engine API e nunca vai para linha de comando, banco de dados, log ou SSE.
- `"JITCONFIG"` entra na lista de redação de variáveis sensíveis (`docker/engine.rs::is_sensitive_name`), impedindo exposição na tela de inspeção de containers.
- O `runner.id` retornado pelo GitHub é persistido em `ci_runners.github_runner_id` para remoção limpa (`DELETE`) caso o runner encerre sem consumir job.

Para conexões GitHub App novas, o manifest aceita `allow_runners` (solicitando `administration: write`). Para conexões já existentes, o administrador habilita **Administration: Read & write** nas permissões do app e aceita na instalação; com `setup_on_update: true`, a atualização sincroniza a coluna `deploy_github_connections.can_manage_runners`.

### 2. Protocolo 10 e permissão `runner` fora do padrão

O protocolo central ↔ agente sobe para `PROTOCOL_VERSION = 10` (handshake estrito) com cinco operações fechadas em `DockerCall`, todas exigindo a nova permissão `Permission::Runner` (`"runner"`), fora do padrão:

- `RunnerReadiness { image }` — informa Docker, arquitetura (`x86_64`/`aarch64`), imagens permitidas/presentes, limite local e recursos do host;
- `RunnerList` — lista containers com o rótulo `com.netmonitor.runner.pool`;
- `RunnerStart { request }` — valida o pedido, faz pull se necessário (`RunnerChunk::Pulling`), cria e inicia o container;
- `RunnerWait { name }` — operação longa (`is_long_running`), acompanha a saída do runner emitindo `RunnerChunk` (`Listening`, `JobStarted`, `JobCompleted`) até encerrar (`RunnerExit`); é **idempotente** — queda do canal ou `Cancel` interrompe apenas o acompanhamento sem derrubar o container em execução;
- `RunnerStop { name }` — para e remove apenas containers marcados com `com.netmonitor.runner.pool`, respeitando `guard()` e `com.netmonitor.protected`.

### 3. Container efêmero e isolado no agente

Cada runner sobe a partir de `spec.rs` (função pura validada por snapshot `insta`) com:

- `Image`: conferida pelo agente contra `AGENT_RUNNER_IMAGES` (padrão `ghcr.io/actions/actions-runner` em tag fixa);
- `Cmd`: `["/home/runner/run.sh"]` fixo no agente (nunca vindo da central);
- `HostConfig`: `AutoRemove: true`, `RestartPolicy: no`, `Privileged: false`, `NetworkMode: "netmonitor-runners"` (rede bridge própria com `com.docker.network.bridge.enable_icc=false`), `PidsLimit: 4096`, `Binds: []`;
- `NanoCpus` e `Memory`: `min(pedido da central, teto local)` a partir de `AGENT_RUNNER_CPUS`, `AGENT_RUNNER_MEMORY` e `AGENT_RUNNER_MAX` (padrão 2);
- `tool_cache`: opcional e **proibido em repositório público**; quando permitido, usa apenas volume nomeado (`netmonitor-runner-cache-<pool>` em `/opt/hostedtoolcache`), nunca bind de diretório do host;
- **nunca** `docker.sock`, bind do host, `CapAdd` nem dispositivos.

### 4. Salvaguardas obrigatórias para repositório público

Quando `GET /repos/{owner}/{repo}` indica repositório público:

1. A criação do pool é bloqueada até que `fork-pr-contributor-approval` esteja em `all_external_contributors` (a central oferece ação em um clique via `POST /api/deploys/runners/github/fork-approval`) **e** o administrador aceite o termo explícito (gravado em `public_ack_by`/`public_ack_at` e auditado).
2. `tool_cache` é recusado pela validação da central e na prontidão.
3. A política de aprovação de forks é revalidada durante a reconciliação: se for afrouxada no GitHub, o pool muda para `error` e deixa de subir novos runners.
4. Nos workflows, a expressão `runs-on` envia `pull_request` de fork para `ubuntu-latest` como camada adicional de conveniência (não como fronteira de segurança, pois forks podem editar workflows).

### 5. Supervisor no líder, estado pelo log e SSE sem polling

- A lógica de decisão mora em `ci_runners/plan.rs` (pura, recebe `now` como parâmetro): inicia vagas livres, adota containers existentes após reconexão via `RunnerList`, marca perdidos, desregistra no GitHub runners que não rodaram job, aplica backoff exponencial (teto 10 min) e contém crash-loop (5 falhas em 10 min → `error`).
- `RunnerSupervisor` vive no `shared_store` (`Clone` + `Arc`, sem `static` de domínio — [ADR 028](028-hexagonal-onde-sim-onde-nao.md)) e roda apenas no líder via `spawn_while_leader(LeaderRole::Background, "runners_github", ...)` ([ADR 025](025-varios-processos-lider-e-notify.md)).
- O andamento do job sai diretamente da saída do container (`RunnerWait` → `RunnerChunk`) e é publicado pelo barramento SSE compartilhado no tópico `deploys:runner-pool` (snapshot `runner-pool:{id}`), sem polling no navegador e sem exigir webhook público.
- Os dados vivem em nova migration (`m20261206_000001_ci_runners`, tabelas `ci_runner_pools` e `ci_runners`, mais `deploy_github_connections.can_manage_runners`), compatível com PostgreSQL e SQLite.

### 6. Opt-in reversível nos workflows

Os workflows selecionam o runner pela variável de repositório `NETMONITOR_RUNNER_LABELS` (ex.: `["self-hosted","netmonitor"]`). Quando a variável não está definida — ou quando o evento é um `pull_request` de fork —, o job usa `ubuntu-latest` sem alteração de comportamento.

- Aplicado em `.github/workflows/ci.yaml` (`rustfmt`, `clippy`, `test-sqlite`, `frontend`) e `.github/workflows/android-apk.yml` (`build`, com passo condicional `android-actions/setup-android` apenas quando `runner.environment == 'self-hosted'`).
- Jobs que dependem de Docker (`test-postgres`, `docker-build`, `agent-image`) e o cron `security-audit.yml` permanecem no GitHub-hosted na v1.

## Alternativas descartadas

- **`registration-token` reutilizável (1 h)**: amplia a janela de abuso se vazar e exige que o agente execute `config.sh` com parâmetros vindos da central. O JIT fixa nome, rótulos e efemeridade no GitHub em uso único.
- **Runner instalado direto no host (sem container)**: sem isolamento de sistema de arquivos, processos ou rede; sobras de um job contaminam o seguinte.
- **Montar `docker.sock` ou DinD na v1**: montar o socket dá root efetivo no host; DinD rootless exige configuração privilegiada/sidecar dedicada e demanda ADR próprio.
- **Consultar a API do GitHub por polling para exibir status**: consome rate limit, atrasa a atualização na interface e viola o modelo orientado a eventos do sistema.
- **Exigir webhook `workflow_job` já na v1**: obrigaria a central a estar exposta na internet mesmo em ambientes de LAN/VPN.
- **Habilitar `runner` no padrão do agente local**: executaria código de CI no mesmo host da central sem consentimento explícito do operador.

## Consequências

### Positivas

- Redução direta no consumo de minutos pagos do GitHub Actions usando servidores já conectados ao NetMonitor.
- Experiência guiada em 4 passos (servidor → repositório → rótulos/capacidade → conferência com ações corretivas), status em tempo real via SSE e snippet pronto para copiar.
- Fronteiras de segurança preservadas: nenhuma abertura de porta no agente, nenhum segredo em log/banco/SSE, isolamento por container efêmero e proteção ativa em repositórios públicos.
- Retorno imediato ao GitHub-hosted removendo a variável `NETMONITOR_RUNNER_LABELS`.

### Custos e trabalho extra

- Incremento do protocolo do agente para v10 (`PROTOCOL_VERSION = 10`), exigindo atualização dos agentes para usar a funcionalidade.
- Nova migration (`m20261206_000001_ci_runners`), elevando o banco principal para 73 tabelas.
- Instalações com GitHub App já criado precisam conceder `Administration: Read & write` uma única vez.
- A rede `netmonitor-runners` isola containers entre si e de outras stacks, mas o tráfego de saída pela bridge ainda alcança a LAN do host; operadores devem aplicar regra `DOCKER-USER` no firewall do host conforme documentado em [`deploy_continuo_github.md`](../deploy_continuo_github.md) (o agente não altera `iptables`).

## Evoluções previstas (v2)

- **Escala a partir de zero e *fork guard* ativo**: assinar o evento `workflow_job` no webhook do GitHub App para subir runners sob demanda e interromper (`RunnerStop`) execuções originadas de fork.
- **Runners de organização**: escopo `organization` usando `organization_self_hosted_runners: write` e `runner_group_id`.
- **Imagem própria com Android SDK / Flutter**: pré-empacotar ferramentas pesadas e liberar via `AGENT_RUNNER_IMAGES`, reduzindo tempo de setup no `android-apk.yml`.
- **Docker dentro dos jobs**: avaliar DinD rootless em sidecar isolado em ADR dedicado.

## Adendo (2026-12-18) — Limites por servidor na central

Os limites operacionais de runners (quantidade simultânea por servidor e tetos opcionais de CPU/memória por runner) passam a ser configurados pela interface da central na tabela `ci_runner_hosts` (migration `m20261218_000001_ci_runner_hosts`, uma linha por `probe_id`, padrão `max_runners = 2` com seed automático para servidores que já possuem pools):

- **Central aplica os limites**: valida criação/edição de pools (sem o antigo teto fixo de 10 por pool), limita o orçamento de novos runners no `RunnerSupervisor` (em disputa no mesmo servidor, o pool mais antigo tem prioridade; reduzir o limite não interrompe runners em execução) e aplica `RunnerLimits::capped_by` antes de enviar `RunnerStartRequest`.
- **Variáveis do agente como teto rígido opcional**: `AGENT_RUNNER_MAX`, `AGENT_RUNNER_CPUS` e `AGENT_RUNNER_MEMORY` saem do `docker-compose.yml` e `.env.example`, mas permanecem suportadas no ambiente do agente como teto local soberano avançado (ADR 011). Sem `AGENT_RUNNER_MAX`, o agente adota o teto absoluto `MAX_RUNNERS_PER_HOST = 32` em vez de 2. `AGENT_RUNNER_IMAGES` permanece no ambiente do agente como lista de segurança.
- **Sem incremento de `PROTOCOL_VERSION`**: `RunnerReadiness` não muda de formato; agentes antigos continuam reportando 2 e a conferência emite aviso orientando atualizar o agente ou definir `AGENT_RUNNER_MAX`.
- **Tempo real e usabilidade**: `GET /api/deploys/runners` retorna também `hosts`, `PUT /api/deploys/runners/github/hosts/{agent_id}` atualiza (somente administrador, auditado) e o SSE `deploys:runner-host` mantém o card **Limites por servidor** sincronizado tanto no topo de `/deploys/runners` quanto em **Configurações → Servidores**.
- **Diagnóstico e operação via IA / MCP + retomada direta de erro**: `get_ci_runners` (`deploys:read`) consulta a prontidão ao vivo dos agentes e executa o diagnóstico puro (`ci_runners/diagnosis.rs`), distinguindo agente local de agente remoto (onde o `.env` da central não se aplica); `ci_runner_action` (`deploys:write`, `McpExposure::DeploysWrite`, admin-only) ajusta limites por servidor, edita/retoma pools e para runners. Pools em `error` podem ser retomados diretamente (`PATCH { enabled: true }` ou botão **Retomar** no card), sem precisar pausar antes.

## Adendo (2026-12-19) — Diagnóstico 100% somente leitura de workflows e execuções

Para explicar rapidamente por que um runner está ocioso sem exigir permissões de escrita no repositório (sem permissão `Variables`, sem migration extra e sem PR automático), a central expõe o diagnóstico somente leitura `GET /api/deploys/runners/pools/{id}/diagnostics` (`ci_runners/diagnostics.rs`), com a mesma permissão de leitura de `GET /api/deploys/runners`:

- **Apenas `Scope::Read`**: reutiliza o token de instalação de leitura que o GitHub App já possui (`contents: read`, `metadata: read`, `actions: read`).
- **Análise pura de workflows (`analyze_workflow`)**: lê `.github/workflows/*.yml`/`.yaml` na branch padrão e classifica cada job em `uses_runner`, `ready_to_migrate` (Linux sem Docker/`services:`, pronto para `runs-on: [self-hosted, netmonitor]`) ou `github_hosted_only` (Windows, macOS, Docker ou `services:`), com dicas opcionais (Flutter/Android, Rust, `gh`).
- **Inspeção de execuções recentes (`inspect_recent_runs`)**: lê `GET /repos/{owner}/{repo}/actions/runs?per_page=5` e os jobs das execuções mais recentes, contabilizando `jobsOnSelfHosted`, `jobsOnGithubHosted` e `unmatchedLabels` (falhas de leitura do Actions preenchem `runsError` sem quebrar a análise de workflows).
- **Diagnóstico consolidado (`summarize_diagnosis`)**: entrega severidade (`ok` | `warning` | `info`), título e detalhe em português claro, acompanhado do trecho mínimo recomendado (`runs-on: [self-hosted, netmonitor]` quando o pool só possui rótulos padrão).

## Adendo (2026-12-22) — Correções da vistoria do fluxo

- **Vagas do agente.** `RunnerWait` tem semáforo próprio, do tamanho do teto de
  runners por servidor. Até a v1.0.23 cada runner vivo ocupava uma das 8 vagas
  de operação longa, e 8 runners deixavam o servidor sem deploy, build nem
  logs. A prontidão e o diagnóstico avisam quando o agente é antigo e o limite
  é de 8 ou mais.
- **Visibilidade conferida antes de cada JIT.** Repositório que ficou público
  depois da criação do pool põe o pool em erro. Não há como aceitar o termo num
  pool existente: é preciso removê-lo e criar outro.
- **Pausar ou reduzir não interrompe job.** O runner sai primeiro do GitHub,
  que recusa remover quem está ocupado; só então o container para. A parada
  pedida pelo operador continua valendo com job em curso.
- **O operador vence a corrida.** Toda gravação do supervisor relê a linha
  travada (`ci_runners/store.rs`) e desiste se o pool foi pausado, removido ou
  mudou de estado. Uma subida que deixou de valer é desfeita.
- **Container que some antes de se conectar é falha** e agenda a espera;
  depois dela, só um runner de prova por vez.
- **Remoção com prazo.** O pool insiste 15 min em tirar os runners do GitHub;
  depois é apagado e a auditoria registra os que sobraram.
- **Memória com unidade.** `16` era lido como 16 bytes. Agora a unidade é
  obrigatória, e a migration `m20261222_000001` corrige o que estava gravado.

Limites conhecidos: um runner já ocioso quando o repositório fica público segue
no ar até ser usado ou parado, e o progresso do pull não aparece na tela.
