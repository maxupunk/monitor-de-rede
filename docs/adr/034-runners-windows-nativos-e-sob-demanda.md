# ADR 034 — Runners Windows nativos pelo agente e escala sob demanda via webhook

## Status

**Aceito** (2026-12-26). Estende o [ADR 011](011-agente-remoto.md) (agente remoto só de saída e política local soberana), o [ADR 021](021-deploy-continuo-pelo-agente.md) (GitHub App da central), o [ADR 025](025-varios-processos-lider-e-notify.md) (rotinas só no líder + `LISTEN`/`NOTIFY`), o [ADR 028](028-hexagonal-onde-sim-onde-nao.md) (estado de processo no `shared_store`, decisão pura com `now`), o [ADR 029](029-runners-github-pelo-agente.md) (runners self-hosted do GitHub pelo agente), o [ADR 031](031-autoatualizacao-do-agente.md) (autoatualização por `Close` 4426) e o [ADR 033](033-atualizacao-do-agente-sob-demanda.md) (atualização sob demanda por `Close` 4427).

## Contexto

O [ADR 029](029-runners-github-pelo-agente.md) resolveu runners self-hosted Linux em containers efêmeros com capacidade fixa por pool. Dois cenários reais ficaram de fora dessa primeira entrega:

1. **Builds Windows nativos (Flutter Desktop Windows, MSVC/CMake, .NET):** workflows em `windows-latest` consomem multiplicador maior de minutos no GitHub-hosted e não rodam nos containers Linux do ADR 029. Usar Windows Containers para cadeias completas de Flutter + Visual Studio Build Tools produz imagens gigantescas (15–25 GB), exige alinhamento rígido de versão de kernel e entra em conflito com o modo Linux do Docker Desktop.
2. **Múltiplos repositórios privados em uma única máquina Windows:** em contas pessoais do GitHub (sem runners de organização), o modo fixo do ADR 029 exige manter pelo menos um runner ocioso por repositório. Numa única VM Windows com recursos finitos, multiplicar pools fixos consome RAM/CPU sem trabalho e gera disputa entre repositórios.

Trazer execução Windows nativa e escala sob demanda para o NetMonitor precisa preservar intactas as fronteiras do sistema (`AGENTS.md` §7):

- o agente no Windows continua **só discando para fora** (nenhuma porta aberta no host);
- a política local (`AGENT_ALLOW`) permanece soberana — a central não a amplia;
- a configuração JIT nunca aparece em linha de comando, disco, banco, log ou SSE;
- sem isolamento de container, código não confiável de repositórios públicos **jamais** pode rodar no modo nativo.

## Decisão

### 1. Protocolo 14 e permissão `runner_native` fora do padrão

O protocolo central ↔ agente sobe para `PROTOCOL_VERSION = 14` (handshake estrito) com um contrato segregado do fluxo Docker (Princípio da Segregação de Interfaces — ISP):

- **Nova permissão `Permission::RunnerNative` (`"runner_native"`):** incluída em `Permission::ALL`, mas **fora de `Policy::default()`** (e fora do padrão do agente local). Um host Windows só executa jobs nativos se o operador habilitar explicitamente `runner_native` no agente.
- **`Command::NativeRunner { call: NativeRunnerCall }`:** variante própria no enum fechado `Command`, totalmente desacoplada de `DockerCall`, para que agentes Windows nativos não dependam de Docker Engine nem carreguem campos de container. Operações fechadas:
  - `Readiness` (`native_runner.readiness`) — reporta sistema operacional, runtime, ferramentas detectadas, estado do binário do runner, recursos do host e se o processo roda elevado;
  - `List` (`native_runner.list`) — lista runners nativos ativos gerenciados pelo agente;
  - `Start { request: NativeRunnerStartRequest }` (`native_runner.start`) — valida o pedido, prepara o workspace efêmero e inicia o processo sob Windows Job Object;
  - `Wait { name }` (`native_runner.wait`) — acompanha a saída do runner em streaming (`RunnerChunk`) até o encerramento (`RunnerExit`), idempotente como no modo Docker;
  - `Stop { name }` (`native_runner.stop`) — encerra o Job Object do runner nomeado e limpa o workspace efêmero.
- **`NativeRunnerStartRequest` sem campo `image`:** carrega apenas `pool_id`, `name`, `jit_config: Secret` (com `Debug` mascarado), `limits: RunnerLimits` e `tool_cache: bool`, validados no agente (`validate()`).
- **`RunnerRuntime` e extensão aditiva de `RunnerReadiness`:** novo enum `RunnerRuntime` (`docker` | `native`), struct `RunnerToolStatus` (`name`, `available`, `version`, `path`) e campos opcionais (`#[serde(default)]`) em `RunnerReadiness`: `os`, `runtime`, `tools`, `is_elevated`, `runner_binary_ready` e `runner_binary_version`.

### 2. Executor Windows nativo no `netmonitor-agent.exe`

O mesmo binário `netmonitor-agent` compilado para `windows-x86_64` passa a operar nativamente no Windows:

- **Canal só de saída, instalação e serviço:** o agente abre apenas a conexão WebSocket de saída para a central (zero porta de escuta no Windows). Pode rodar como **Windows Service** (`--service`) em produção ou em modo console para testes locais. A central expõe o instalador PowerShell em `GET /api/agents/install.ps1` e publica o binário `windows-x86_64` em `/api/agents/download/windows-x86_64` e no manifesto `/api/agents/release`.
- **Autoatualização segura no Windows:** responde aos mesmos quadros WebSocket `Close` **4426** ([ADR 031](031-autoatualizacao-do-agente.md)) e **4427** ([ADR 033](033-atualizacao-do-agente-sob-demanda.md)), baixando o executável apenas da própria central com conferência de tamanho e SHA-256, proibição estrita de rebaixamento e respeito a `AGENT_AUTO_UPDATE=false`. Como o Windows não permite sobrescrever o `.exe` em uso nem possui `execve`, a troca renomeia o executável corrente em uso, posiciona o novo binário verificado no lugar e reinicia o serviço/processo de forma segura.
- **Contenção de processos por Windows Job Object:** cada runner é associado a um **Windows Job Object** configurado com `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` e limites opcionais de memória e CPU (`RunnerLimits`, respeitando o teto local). Quando o job termina, é cancelado (`Stop`) ou o agente cai, o fechamento do handle encerra toda a árvore de processos (`Runner.Listener.exe`, `Runner.Worker.exe`, `msbuild.exe`, `cl.exe`, `dart.exe`, `cmake.exe`), impedindo processos órfãos e arquivos travados.
- **Workspace efêmero com junction NTFS (sem precisar de admin):** cada execução ganha um diretório isolado em `<state>\runners\<nome>\` com `_work`, `TEMP` e `TMP` próprios, removido ao final. As pastas `bin` e `externals` são ligadas por **junction NTFS** — que no Windows não exige privilégio administrativo de symlink — apontando para o pacote oficial `actions-runner-win-x64` baixado com SHA-256 verificado (ou pré-instalado em `AGENT_RUNNER_BIN_DIR`).
- **Segredo JIT restrito ao ambiente do filho:** `ACTIONS_RUNNER_INPUT_JITCONFIG` viaja encapsulado em `Secret` e é injetado **exclusivamente** no bloco de variáveis de ambiente do processo filho do runner — nunca em argumentos de linha de comando, arquivo em disco, banco de dados, log ou SSE.
- **Cache persistente opcional (`tool_cache = true`):** quando habilitado no pool, aponta `RUNNER_TOOL_CACHE` e `PUB_CACHE` para subdiretórios controlados dentro do diretório de estado do agente, acelerando dependências Flutter/Dart e SDKs sem expor caminhos arbitrários do host. Permanece **sempre proibido em repositório público**.
- **Progresso e concorrência (DRY):** o acompanhamento de saída reutiliza `log_parse::{LineBuffer, parse_line}` para emitir os mesmos eventos `RunnerChunk` (`Listening`, `JobStarted`, `JobCompleted`) pelo barramento SSE global (`deploys:runner-pool`, zero polling) e utiliza o mesmo semáforo dedicado `MAX_RUNNER_WAITS` (ADR 029, adendo de 2026-12-22).
- **Diagnóstico de prontidão Windows:** `NativeRunnerCall::Readiness` verifica e reporta `git`, `flutter`, `cmake`, `vswhere`/Visual Studio Build Tools e `dotnet`, além de RAM, espaço em disco, prontidão/versão do pacote do runner (`runner_binary_ready`, `runner_binary_version`) e aviso explícito quando o serviço roda elevado como Administrador (`is_elevated`), orientando o uso de uma conta sem privilégios administrativos.

### 3. Escala sob demanda (`scaling_mode = "on_demand"`) via webhook `workflow_job`

Para evitar runners ociosos e permitir compartilhamento justo de uma única VM Windows entre vários repositórios privados:

- **Evento `workflow_job` no GitHub App:** o manifest do GitHub App ([ADR 021](021-deploy-continuo-pelo-agente.md)) passa a incluir `"workflow_job"` nos eventos padrão quando `allow_runners` está habilitado. O recebimento reutiliza o mesmo endpoint de webhook da central com validação da assinatura HMAC (`X-Hub-Signature-256`) **antes** de ler o corpo da requisição.
- **Nova migration `m20261226_000001_ci_runner_modes_and_demand`:** compatível com PostgreSQL 18 e SQLite, idempotente (`has_column`/`has_table`) e reversível (sem editar migrations publicadas):
  - `ci_runner_pools`: adiciona `runtime` (`VARCHAR(16)`, padrão `"docker"`) e `scaling_mode` (`VARCHAR(16)`, padrão `"fixed"`);
  - `deploy_github_connections`: adiciona `last_workflow_job_at` (timestamp anulável com fuso) para confirmar na interface que os eventos `workflow_job` estão chegando;
  - nova tabela `ci_runner_demand`: registra demandas recebidas (`id`, `pool_id` FK com `ON DELETE CASCADE`, `github_job_id` com índice único para idempotência contra reentregas, `job_name`, `labels`, `status` padrão `"queued"`, `received_at`, `expires_at` com TTL de 60 min e timestamps), indexada por `(pool_id, status, received_at)`.
- **Fila justa FIFO por servidor (`probe_id`):** o supervisor no líder ([ADR 025](025-varios-processos-lider-e-notify.md), planejamento puro com `now` conforme [ADR 028](028-hexagonal-onde-sim-onde-nao.md)) mantém 0 runners ociosos em pools `on_demand` e dispara a criação de um runner JIT apenas quando existe demanda `queued` compatível com os rótulos do pool. Quando vários repositórios disputam o mesmo servidor (`probe_id`), as vagas dentro do orçamento de `max_runners` (`ci_runner_hosts`) são alocadas em ordem estrita **FIFO por `received_at`**. Entradas não atendidas ou órfãs expiram automaticamente após o TTL de 60 min.
- **Compatibilidade com o modo fixo:** `scaling_mode = "fixed"` permanece como padrão para pools existentes e para instalações em LAN/VPN sem webhook público alcançável.

### 4. Trava absoluta de segurança — repositórios privados apenas no modo nativo

No modo container ([ADR 029](029-runners-github-pelo-agente.md)), repositórios públicos são admitidos mediante política de aprovação de forks e termo auditado porque cada job é isolado em container efêmero sem privilégios. No modo nativo (`runtime = "native"`), não há isolamento de container nem de rede do host: qualquer execução maliciosa em PR ou workflow rodaria diretamente no sistema operacional Windows.

Por isso, `runtime = "native"` **recusa sempre repositórios públicos**, sem termo de aceite nem exceção configurável. A trava é aplicada em quatro camadas independentes:

1. **Conferência de prontidão (`readiness`):** bloqueia o avanço no assistente quando o repositório é público e o runtime é nativo;
2. **Criação e edição de pool (`pools`):** recusa persistir pool com `runtime = "native"` associado a repositório público (HTTP 422);
3. **Webhook `workflow_job`:** descarta imediatamente eventos de repositórios públicos antes de gravar demanda em `ci_runner_demand` para pools nativos;
4. **Supervisor antes de cada JIT:** revalida a visibilidade do repositório antes de chamar `generate-jitconfig`; se um repositório privado tiver sido tornado público posteriormente, o pool entra imediatamente em estado `error` e nenhum runner nativo é iniciado.

## Alternativas descartadas

- **Acesso SSH ou WinRM da central para o Windows:** inverte a fronteira central do [ADR 011](011-agente-remoto.md) ao exigir porta administrativa aberta no host Windows e credenciais remotas na central, é frágil para builds longos com streaming em tempo real e aumenta a superfície de exposição da configuração JIT em comandos remotos.
- **Windows Containers para Flutter + MSVC:** imagens com Visual Studio Build Tools, Windows SDK e Flutter ocupam 15–25 GB, conflitam com o modo Linux do Docker Desktop, exigem correspondência estrita de versão entre kernel do host e imagem base e introduzem custos de licenciamento e I/O que inviabilizam uso rotineiro em VMs compactas.
- **Runner oficial do GitHub instalado de forma persistente no host sem isolamento:** acumula sujeira em `_work` e `TEMP` entre execuções, deixa processos órfãos (`msbuild.exe`, `cl.exe`, `dart.exe`) travando diretórios no Windows, depende de registro duradouro em vez de JIT efêmero e não oferece fila FIFO compartilhada sob o orçamento de um único host.

## Consequências

### Positivas

- Permite executar workflows Windows nativos (Flutter Desktop, MSVC, CMake, .NET) usando a mesma central, o mesmo agente só de saída e a mesma tela `/deploys/runners` em tempo real via SSE.
- A escala sob demanda (`on_demand`) com fila FIFO por servidor permite que **uma única VM Windows** atenda múltiplos repositórios privados de conta pessoal sem runners ociosos e sem disputa descontrolada de RAM/CPU.
- Windows Job Object + workspace efêmero + junction NTFS entregam limpeza determinística de árvore de processos e arquivos sem exigir execução como Administrador.
- Defesa em profundidade em quatro camadas impede categoricamente execução de repositórios públicos no modo nativo.

### Custos e trabalho extra

- Incremento do protocolo do agente para **v14** (`PROTOCOL_VERSION = 14`); agentes anteriores são recusados com `Close` 4426 e se autoatualizam pela central ([ADR 031](031-autoatualizacao-do-agente.md)).
- Nova migration `m20261226_000001_ci_runner_modes_and_demand` nos dialetos PostgreSQL 18 e SQLite, incluindo a tabela `ci_runner_demand` no catálogo e truncamento de testes.
- Empacotamento e publicação do binário `windows-x86_64` (`netmonitor-agent.exe`) no fluxo de build/release e manutenção do instalador `install.ps1`.
- O modo `on_demand` requer que o webhook do GitHub App consiga entregar eventos `workflow_job` na central via HTTPS; instalações sem exposição externa continuam utilizando `scaling_mode = "fixed"`.
- Embora o Job Object e o workspace efêmero contenham sobras entre jobs, o processo roda no mesmo sistema operacional do host: recomenda-se conta sem privilégios administrativos (sinalizada por `is_elevated`) em VM dedicada a repositórios privados confiáveis.
