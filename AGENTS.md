# Diretrizes do Projeto para Agentes IA

> **O backend é Rust (Loco.rs), em `backend/`. Ponto.** Não existe outro
> backend no repositório, nem "referência de comportamento" a consultar: se a
> pergunta é como o sistema se comporta, a resposta está em `backend/`.

> **Sempre seguir as boas práticas, princípios SOLID e DRY** — e sempre buscar
> a melhor usabilidade e experiência de usuário. Vale para toda tarefa, por
> menor que seja: antes de escrever, procure o que já existe para reaproveitar
> (§11); ao terminar, confira se a tela ficou clara para quem usa (§12) e se
> cada peça tem uma responsabilidade só (§10).

> **Fluxo de branches (`dev` → `main`):** mantenha apenas `main` e `dev` como
> branches fixas. Toda nova feature, evolução ou correção deve ser desenvolvida
> na branch `dev` (ou em branch temporária derivada dela) e só ir para `main`
> depois de concluída, revisada e com todas as validações (§1) passando. Ao
> mesclar, remova branches temporárias já integradas.

## 🧪 Padrões Obrigatórios de Teste & Estabilidade

1. **Validação Obrigatória Pré-Finalização**:
   - **Frontend (Flutter — Web PWA & Android)**, rodados a partir de `frontend/`:
     ```bash
     dart format --output=none --set-exit-if-changed lib test
     flutter analyze
     flutter test
     flutter build web --release --no-web-resources-cdn
     ```
     (Ou da raiz via `package.json`: `npm run format:check`, `npm run lint`, `npm run test`, `npm run build`).
   - **Backend (Rust)**:
     ```bash
     cargo fmt --all --check
     cargo clippy --all-targets -- -D warnings
     cargo test
     cargo build --release
     ```
     Rodados a partir de `backend/`. Os quatro precisam passar — é
     critério de aceite, não sugestão.

2. **Regras de Qualidade Flutter / Material Design 3**:
   - Sempre guardar `mounted` / `context.mounted` após operações assíncronas antes de usar `setState`, `context` ou `ref`.
   - Nunca chamar `ref.read(...)` dentro de `dispose()` — capture referências de notifiers em `initState()` quando precisar limpar estado no `dispose()`.
   - Todo `DropdownButtonFormField` / `AppDropdownFormField` deve validar `initialValue` contra a lista de itens atual para evitar `AssertionError` em runtime.
   - Respeitar as guardas automáticas de arquitetura e convenção em `frontend/test/conventions/solid_dry_conventions_test.dart`.

3. **Independência de Ambiente (Docker / Local)**:
   - O backend Rust roda **só em PostgreSQL 18** em produção e em
     desenvolvimento (o banco do `docker compose`,
     [ADR 020](docs/adr/020-postgresql-padrao-do-container.md), com os logs de
     syslog no banco `netmonitor_logs` do mesmo servidor; em dev, o
     `docker-compose.dev.yml`). O **SQLite é só o banco da suíte de testes** —
     o boot recusa uma URL SQLite fora do ambiente de teste. Toda consulta
     continua precisando valer nos dois dialetos: quebrar o Postgres quebra a
     instalação, e quebrar o SQLite quebra a suíte. Não reintroduza SQLite em
     configuração de dev ou de produção.
   - **O sistema está em produção** (desde 2026-11-25). Migration já
     publicada **nunca é editada**: toda mudança de esquema é uma migration
     **nova** (`mAAAAMMDD_NNNNNN_*`, registrada no fim da lista), que leva o
     banco instalado ao esquema novo sem perder dados — inclusive movendo o
     dado que muda de lugar (ex.: um segredo que passa a ser cifrado). Ela
     precisa valer num banco recém-criado e num já instalado, nos dois
     dialetos. Campo, rota ou tópico removido some do código só depois que a
     migration que o substitui estiver publicada.
   - **Transação que escreve abre com `shared::transaction::begin_write`**,
     nunca com `begin()`: o `BEGIN` deferido do SQLite falha na hora com
     `database is locked` quando outra conexão escreve entre a leitura e a
     escrita da transação (`BEGIN IMMEDIATE` espera a vez; no PostgreSQL a
     opção é ignorada).
   - **Entidades do `sea-orm` são geradas contra o PostgreSQL**, nunca contra o
     SQLite: o SQLite reporta todo inteiro como `INTEGER` e o `db entities`
     rodado contra ele produz `i64` onde o Postgres tem `INT4` — e aí o `sqlx`
     recusa a leitura em produção.
   - **Instalação por imagens publicadas** (`docs/instalacao_docker.md`):
     o `docker-compose.yml` e o `docker-compose.host.yml` vão como anexos da
     release e são usados sem o repositório — nada de `build:` nem de
     `- ./` montado (compilar fica no `docker-compose.build.yml`).
     Eles precisam valer no **Compose do Synology**, que é antigo: nada de
     `configs.content` (2.23.1+) nem outro recurso recente; o `!reset`
     (2.24.4+) só no override de host. Os quatro compose passam por
     `docker compose config --quiet` no CI.
   - **Workflow `docker-images.yml`**: o nome de um artefato não pode ser
     prefixo do de outro. `netmonitor` é prefixo de `netmonitor-agent`, então
     o separador é `_` (`digests_<imagem>_<arq>`, filtro
     `digests_<imagem>_*`); com `-`, a central juntou os digests do agente e a
     publicação falhou com `not found`. Tag criada pelo `GITHUB_TOKEN` não
     dispara `push` em outro workflow: quem chama o `docker-images.yml` é o
     `gh workflow run` do `android-apk.yml`. Não republique uma tag antiga com
     o workflow novo: o compose anexado sai do código daquela tag.
     A publicação espera o CI do mesmo commit (`require-ci.yml`), recusa APK
     sem a assinatura de release e não troca o APK nem o `latest` por código
     mais antigo (`docs/android-release.md`).
   - **Alinhamento de Dependências (frontend)**: ao atualizar/adicionar
     dependências em `frontend/pubspec.yaml`, rode `flutter pub get` em
     `frontend/` para sincronizar o `pubspec.lock`.

4. **Práticas de Teste (Rust)**:
   - **Isolamento de Banco**: testes de requisição usam
     `request_with_config::<App, _, _>`; o `Hooks::truncate` limpa as 78 tabelas
     entre eles.
   - **`#[serial]`** em tudo que toca estado global de processo: `ScanSessionService`,
     o cofre de chaves da VPN, o rate limiter e qualquer teste que mexa em
     variável de ambiente.
   - **Timeouts**: 5 s por teste de rede nativo (`ping`, `socket`).
   - **Ambiente Local**: apenas `127.0.0.1` ou `localhost` — nada de alvo externo.
   - Funções puras têm teste unitário no próprio módulo (`#[cfg(test)] mod tests`);
     artefatos textuais (scripts de VPN, `wg0.conf`) usam snapshot `insta`.

5. **Documentação & Roadmap**:
   - Atualize `docs/roadmap.md` marcando itens concluídos com `[x]` e badge
     `🟢 Concluído`.
   - Consulte [arquitetura.md](docs/arquitetura.md) (o sistema como ele é),
     [adr/](docs/adr/README.md) (decisões vigentes) e, para a frente atual,
     [roadmap_arquitetura_modular.md](docs/roadmap_arquitetura_modular.md).
     Os padrões de teste são os do §4 acima.

6. **Preservação e Regras de Negócio do Módulo `vpn-probe`**:
   - **Agente Dedicado (`vpn-probe`)**: mede ICMP/SNMP na faixa `10.8.0.x` de
     dentro do namespace de rede do WireGuard. Na topologia padrão esse
     namespace é o do **próprio container** — a `wg0` é do processo da API, o
     agente não é registrado no boot e os monitores da VPN rodam locais.
     `VPN_PROBE_EXTERNAL=true` ativa o arranjo com o agente à parte. O código
     do agente, do registrador e do provisionador continua obrigatório: é ele
     que sustenta os dois arranjos.
   - **Token Fallback Padrão (`DEFAULT_VPN_PROBE_TOKEN`)**: o registrador
     (`crates/nucleo/src/services/probes/vpn_registrar.rs`) e o agente
     (`crates/nucleo/src/services/probes/agent.rs`)
     **DEVEM** usar `DEFAULT_VPN_PROBE_TOKEN = "default_vpn_probe_token"` como
     fallback quando `VPN_PROBE_TOKEN`/`PROBE_TOKEN` não estiverem definidos.
     **NUNCA remova este fallback**: é ele que garante registro e autenticação
     zero-config em containers Docker. É também a razão de
     `probes.token_hash` não ter índice único.
   - **Comando CLI de Registro**: `backend-cli task vpn_probe_register`
     (`src/tasks/vpn_probe_register.rs`) gera ou reutiliza o token do probe e o
     exibe no terminal. **NÃO remover** este comando nem o `vpn_registrar`.
   - **Fallback de Execução Local no Agendador** (`src/tasks/scheduler_run.rs`):
     se o probe estiver offline por qualquer motivo, o agendador **DEVE** tentar
     a execução local via `run_monitor` antes de reportar `unknown`. **NÃO
     remover essa tratativa.**

7. **Fronteiras que não se atravessam**:
   - O processo da API **nunca** executa `wg` nem `docker exec`. Ele escreve
     `<iface>.conf` e lê `<iface>.status` em `WG_CONFIG_DIR`; quem aplica é o
     watcher (`docker/wireguard-watcher.sh`), um processo root separado. O
     container ganhou `NET_ADMIN` quando o WireGuard passou a morar nele, mas o
     processo da API **não**: o entrypoint o chama com
     `setpriv --inh-caps=-all` e ele roda com `CapEff` zerado. Mover o `wg`
     para dentro da API atravessaria a fronteira; aproximar os dois processos,
     não.
   - O ping usa socket ICMP `SOCK_DGRAM` (ADR 003) — sem `CAP_NET_RAW` e sem
     `execFile('ping')`. O `sysctl net.ipv4.ping_group_range` está no compose.
   - A chave privada de um peer **nunca** vai ao banco: vive no cofre em memória
     até a primeira leitura. Depois disso, só rotacionando.
   - O agente remoto (`netmonitor-agent`, ADR 011) **só disca para fora**: nunca
     abra porta nele nem faça a central chamá-lo. `docker compose` roda **só no
     agente**, no host dele; a central continua sem CLI `docker`. A política
     local (`AGENT_ALLOW`) é soberana — a central não a amplia — e comandos
     Docker novos entram no enum fechado de `crates/agent-protocol/src/protocol.rs`, cada
     um com a sua permissão. Proxy genérico para a Engine é proibido.
   - **Autoatualização do agente** (ADR 031/033): o agente só se atualiza ao ser
     recusado por versão (quadro `Close` 4426, fora do envelope — não suba o
     protocolo para isso) ou a pedido do operador pela central (quadro `Close`
     4427, ADR 033), só a partir da **própria central** (`/api/agents/release`
     + `/download/{arch}`, SHA-256 conferido), **nunca rebaixa** e roda o binário
     novo do diretório de estado, com o mesmo sandbox — sem serviço root nem
     escrita em `/usr/local/bin`. A recusa fica em `probes.refused_protocol` e a
     tela diz qual lado atualizar.
   - **O processo da API não monta o `docker.sock`** (ADR 014). O Docker da
     central é o do **agente local** — o serviço `netmonitor-agent` do compose,
     ao lado da API, registrado pelo token que ela grava em
     `LOCAL_AGENT_TOKEN_FILE` (nunca um token padrão). Todo host Docker é um
     agente (`HostKey` = `agent-<id>`): não recrie a variante "local", rotas sem
     `{host}` nem coletor/amostrador Docker na central. Containers com
     `com.netmonitor.protected=true` não são parados, recriados nem removidos
     pelo agente (`docker/protection.rs`).
   - **Ponte de banco** (ADR 013): o backup de um banco da rede do agente passa
     por `Command::DatabaseTunnel` — o agente **só copia bytes** até um
     `host:porta` de `AGENT_DATABASE_TARGETS` (lista local obrigatória, rede
     privada), com a permissão `database` fora do padrão. O dump continua
     **na central**: não leve driver de banco, SQL ou credencial de destino ao
     agente, e não generalize a ponte para outros protocolos sem um ADR. Os
     dados vão em quadros binários com janela de crédito, na fila de menor
     prioridade — não os mova para o canal de controle. Mudança que um lado
     não entenderia sobe `PROTOCOL_VERSION` (o handshake é estrito); não
     crie campo de "recursos opcionais" para conviver com versão antiga.
   - **Deploy contínuo** (ADR 021): o agente só escreve dentro de
     `AGENT_STACKS_DIR` (no container, um volume em `/stacks` cujo caminho no
     host o agente descobre — `docker/stacks/host_path.rs`), só com a
     permissão `deploy` (fora do padrão) e só pela operação fechada
     `DockerCall::StackDeploy` — nunca um shell nem um caminho vindo da
     central. Token do Git e senha do registry vão no ambiente do processo
     filho (nunca na linha de comando, no `.git/config` ou no
     `~/.docker/config.json` do host); o `.env` mora cifrado na central e é
     gravado `0600`. Quem decide quando é a central (aprovação, janela,
     fila, rollback); o agente só aplica uma revisão. O aviso do GitHub é
     provado por OIDC — não troque por token na URL nem por segredo
     compartilhado. O acesso ao GitHub é o **GitHub App da central** (um por
     central, criado pelo manifest): a chave dele nunca sai da central, o
     agente recebe um token de instalação de uma hora, só leitura e só do
     repositório; qual credencial vai em cada uso é decidido só em
     `deploys::access`. O PR do workflow sai de uma branch do NetMonitor,
     nunca direto na branch padrão.
   - **Compilação no servidor e registry** (ADR 022/023): quem compila é
     um **agente** com a permissão `build` (fora do padrão), só pela operação
     fechada `DockerCall::ImageBuild` e só no builder BuildKit dedicado
     (`netmonitor-builder`, rede própria, sem `docker.sock` nem disco do
     host) — a API nunca compila. Segredo de build vai só como `--secret`
     (ambiente do processo filho), nunca como `--build-arg`. A imagem viaja
     pelo canal do agente (`ImageExport`/`ImageImport`, quadros binários):
     o host nunca chama a central. O aviso de push do GitHub App é provado
     pela assinatura HMAC (`X-Hub-Signature-256`) antes de ler o corpo; não
     compile PR. O registry fica em `/v2` na raiz, autentica pelo token do
     Docker (JWT de 5 min derivado da `ENCRYPTION_KEY`), e **token pessoal só
     vale de origem interna/VPN** — pela borda pública ele é recusado. O IP
     de origem vem só de `shared::client_addr` (`TRUSTED_PROXIES`): não leia
     `X-Forwarded-For` direto. A varredura lê SBOM e bancos de pacotes, nunca
     executa conteúdo da imagem; tag de commit é imutável.
   - **Runners do GitHub** (ADR 029): o runner é um container **efêmero**
     (um job, configuração JIT) criado pelo agente só pelas operações fechadas
     `DockerCall::Runner*`, sob a permissão `runner` (fora do padrão), na rede
     `netmonitor-runners`, sem `docker.sock`, sem disco do host e sem
     privilégio. A configuração JIT é gerada **só na central** pelo GitHub App
     (`administration: write`, token de um repositório) e vai como `Secret` no
     ambiente do container, nunca em linha de comando, banco, log ou SSE.
     Imagem só da lista local `AGENT_RUNNER_IMAGES`. Repo público exige a
     aprovação de PR de fork em `all_external_contributors` e o termo aceito;
     cache entre jobs é recusado em repo público. Quem decide quantos e quando
     é a central; o agente só sobe, acompanha e remove.
   - **Atualização de imagens** (ADR 030): quem confere se há versão nova é a
     **central** (HEAD de manifest, com cache e limite por registry, num
     verificador compartilhado no líder; registry próprio pelo banco). O agente
     só lista (`read`) e atualiza pela operação fechada
     `DockerCall::UpdateContainer` (`update`), com healthcheck e rollback. A
     credencial vai só no pull, em `X-Registry-Auth`, e só se for do registry
     da imagem. O aviso do CI é o OIDC do ADR 021 em
     `/api/deploy-hooks/github/images`, e o token não escolhe alvo: só casa com
     política `auto_ci` que nomeia o repositório. `com.netmonitor.update=disabled`
     no container é soberano; protegidos e projetos de deploy nunca são
     atualizados por aqui.
   - **Migração entre servidores** (ADR 026): os bytes vão **origem →
     central → destino**, cada perna pela ponte do seu agente — nunca um
     agente falando com outro. A origem só entrega (`VolumeExport`,
     `ImageSave`) e o destino só grava pelas operações fechadas
     (`VolumeImport`, que recusa volume com dados, e `StackDeploy` com
     `StackSource::Inline`, ainda a única escrita em `AGENT_STACKS_DIR`),
     sob a permissão `migrate` (fora do padrão). O compose do destino é
     reconstruído pela central a partir da Engine; não leia o disco do host
     para isso. A origem nunca é derrubada nem removida sem o operador:
     derrubar a deixa guardada (política de reinício `no`, containers e
     volumes intactos) e remover de vez exige o nome digitado. Toda falha
     devolve a origem. O compose e o `.env` da migração ficam cifrados na
     central, e a pasta dela no destino sai quando ela é desfeita, só por
     `DockerCall::StackDiscard` (sem caminho no pedido, com a marca da migração
     conferida no compose). O
     `rsync` (`Command::VolumeSync`) roda só em auxiliares **sem rede**,
     ligados às pontes pela entrada e saída padrão; o destino confere o
     comando do servidor antes de executá-lo e só grava num volume vazio ou
     no desta migração. A imagem `netmonitor-rsync` vem da central pelo
     `ImageImport` — não a baixe da internet no host. A IA decide sobre a
     origem (sempre confirmada), mas não começa migração nem remove origem.
   - **Limpeza do resíduo de projeto** (ADR 032): o agente só apaga arquivos
     fora de `AGENT_STACKS_DIR` pela operação fechada `DockerCall::ProjectPrune`,
     sob a permissão `cleanup` (fora do padrão), na pasta que a **Engine**
     informa (label `working_dir`) — nunca um caminho vindo da central — e só
     a prévia aprovada (token refeito no agente, nome digitado). Lê e remove
     num auxiliar sem rede com só a pasta montada e scripts fixos; não vira
     shell nem limpeza genérica de disco. Serviço com `build:` vivo ou imagem
     compilada no servidor impede.
   - **Conexão OAuth do MCP** (ADR 035): o OAuth só leva a um token
     `mcp_tokens` comum — não crie outra credencial nem tabela de clientes ou
     códigos (são conteúdo cifrado; o uso único vem do índice de `token_hash`).
     PKCE `S256` e endereço de volta idêntico ao registrado são obrigatórios,
     a tela abre em somente leitura e todas as rotas passam por
     `auth::admit_origin`.
   - **Plugins de dispositivo** (ADR 012): o script Rhai roda **só** no sandbox
     da central e **nunca** abre socket — toda E/S passa por
     `plugins::transport::DeviceTransport`, que só alcança o IP cadastrado. O
     agente remoto recebe apenas `Command::DeviceIo` (operação unitária, permissão
     `device_io` fora do padrão), nunca o script. Senha de equipamento nunca vai
     para a tela, a IA ou o script (`{{password}}` é trocado no transporte). Todo
     acesso da IA a equipamento é `ToolKind::DeviceAccess`, confirmado a cada
     chamada — a única exceção é o modo "Aceitar automaticamente" aceito com termo
     para aquela conversa e aquele equipamento. Plugin importado entra em
     quarentena; não crie atalho que o instale sem a revisão. Ação com
     `reveals: true` (a senha atual de uma rede, para conferir ao editar) só roda
     por `plugins::reveal`: na hora, para o administrador que pediu, sem gravar
     execução, saída ou transcrição e sem publicar no SSE. `runs::prepare` a
     recusa — não abra outro caminho (lote, IA, validação) para ela.
   - Controller extrai, valida, delega e serializa. Regra de negócio vive em
     `services/` do crate dono (`crates/nucleo` para o Núcleo, o crate da
     área para as demais), testável sem HTTP.

8. **Edições Cirúrgicas e Preservação de Formatação / Indentação (Economia de Tokens)**:
   - **Edições cirúrgicas**: Faça apenas modificações pontuais no escopo estrito da tarefa. **NUNCA** reformate arquivos inteiros nem altere a indentação, espaçamento ou quebras de linha de blocos de código não relacionados à mudança funcional.
   - **Evitar retrabalho com formatadores**: O repositório já possui formatadores padronizados (`cargo fmt` no backend e `dart format` no frontend). Alterar indentação arbitrariamente faz com que a etapa de validação (`format`) precise desfazer ou reformatar tudo, inflando diffs e desperdiçando tokens desnecessariamente.
   - **Respeite o estilo local**: Ao escrever código novo, siga rigorosamente o padrão de indentação e espaçamento já presente no arquivo para que o formatador não precise reformatar o bloco na validação final.
   - **NUNCA gaste tempo alterando indentação — regra para todos os agentes**: indentação, quebras de linha, espaços, aspas e ponto e vírgula **são trabalho do formatador, não do agente**. Não faça edições, passadas ou rodadas extras só para ajustar estilo, não "corrija" indentação à mão e não reescreva um bloco para ele "ficar bonito". Escreva o código funcional e rode o formatador **uma única vez**, no fim.
   - **Um dono por estilo, sem conflito**:
     - Frontend: o **`dart format`** é o único dono do estilo, e o **`flutter analyze`** (`frontend/analysis_options.yaml`) aponta apenas problemas de código. Ordem única: `dart format lib test` → `flutter analyze`.
     - Backend: o **`cargo fmt`** (`backend/.rustfmt.toml`, 4 espaços, 100 colunas) é o único dono.
     - O `.editorconfig` segue os dois (Rust com 4 espaços, Dart e o resto com 2), para o editor não brigar com o formatador.

9. **Tempo Real Exclusivamente por SSE — Polling Proibido**:
   - **É proibido implementar polling no frontend sob qualquer forma**: não usar `setInterval`, `setTimeout` recursivo, `refetchInterval`, loops temporizados, watchers que consultam repetidamente a API ou qualquer mecanismo equivalente para atualizar dados automaticamente.
   - Toda atualização automática ou em tempo real deve chegar pelo stream SSE compartilhado (`GET /api/events/stream`) e ser aplicada diretamente nas stores em memória. **Não criar endpoints SSE paralelos por tela** quando o barramento global puder transportar o evento.
   - Uma queda do SSE deve usar apenas a reconexão com backoff do `EventSource`; **nunca adicionar polling como fallback**.
   - Para o estado inicial de recursos em tempo real, o backend deve publicar um snapshot pelo SSE ao detectar assinantes. Não fazer hidratação automática por chamadas HTTP repetidas ou por temporizadores.
   - Requisições HTTP pontuais continuam permitidas somente para ações explícitas do usuário, comandos, formulários, paginação/histórico não-live, downloads e abertura de detalhes sob demanda. Elas não podem formar um ciclo automático de atualização.
   - Quando a fonte não oferecer push (por exemplo, métricas da Docker Engine), admite-se apenas **um coletor compartilhado no backend**, condicionado à existência de assinantes e distribuído por SSE para todas as abas. Nunca criar um ciclo de coleta por cliente.
   - Ao alterar uma área em tempo real, remover pollers preexistentes no mesmo escopo e adicionar teste que prove que o snapshot SSE atualiza o estado sem chamar novamente os endpoints de consulta.

10. **Princípios de Design de Software (SOLID) & Clean Architecture**:
    - **S — Responsabilidade Única (Single Responsibility)**:
      - **Controllers** (`controllers/` de cada crate): Extraem parâmetros de rota/query/corpo, validam DTOs de entrada, delegam imediatamente para serviços (`services/`) e retornam a resposta formatada delegando a serialização para `views/` ou DTOs. Jamais escreva SQL, lógica de negócio, transformações complexas de dados ou formatação de exportação dentro de controllers.
      - **Services** (`services/` de cada crate — `crates/nucleo/src/services/` no Núcleo): Contêm regras de negócio puras, orquestração e fluxos de domínio. Devem ser testáveis sem camada HTTP (sem axum/loco requests).
      - **Views** (`views/` de cada crate): Responsáveis por formatação, hidratação de apresentação, serialização de envelopes e renderização de relatórios/exportações (ex: CSV, plain text).
      - **Entidades e Repositórios** (`crates/core/src/models/`, `services/**/repository.rs`): Responsáveis pelo acesso a dados, mapeamento relacional e consultas otimizadas.
      - **Frontend (Flutter / Riverpod / GoRouter)**: Widgets tratam da interação do usuário e da árvore visual; Riverpod `Notifier`s (`features/*/providers/`) tratam do estado reativo e chamadas a endpoints; utilitários centralizados (`lib/core/utils/formatters.dart`, `json_parsers.dart`, `error_utils.dart`) tratam de formatação, parsing e erros (DRY absoluto).
    - **O — Aberto/Fechado (Open/Closed)**:
      - Módulos e serviços devem ser abertos para extensão e fechados para modificação.
      - Use traits e enums polimórficos para novos comportamentos (ex: runners de monitoramento, drivers de notificação, regras de alerta) em vez de blocos gigantes de `match`/`if` espalhados pelo código.
    - **L — Substituição de Liskov (Liskov Substitution)**:
      - Abstrações e implementações de traits devem ser substituíveis sem violar invariantes do sistema.
      - **Regra de Ouro dos Bancos**: Toda consulta, migração ou comando SeaORM DEVE produzir o mesmo comportamento tanto em SQLite quanto em PostgreSQL.
    - **I — Segregação de Interfaces (Interface Segregation)**:
      - DTOs, traits e contratos de funções devem ser enxutos e focados no caso de uso específico. Nunca crie DTOs ou interfaces infladas ("god objects") que forçam o consumidor a carregar dados irrelevantes.
    - **D — Inversão de Dependência (Dependency Inversion)**:
      - Dependa de abstrações, não de implementações concretas: serviços de banco operam sobre generic `C: ConnectionTrait`, permitindo testes unitários com SQLite em memória (`sqlite::memory:`).
      - Serviços e clientes externos (SNMP, ICMP, Docker) são providos via contexto injetado (`AppContext.shared_store`).
      - **Estado de domínio do processo não mora em `static`** ([ADR 028](docs/adr/028-hexagonal-onde-sim-onde-nao.md)): vira um objeto `Clone` (com `Arc`) no `shared_store`, lido por `from_context`. Memória chaveada por id do banco implementa `netmonitor_core::memory::IdKeyedMemory` e entra em `registries::install_id_keyed_memories`; quem invalida ids (`truncate`, restauração de backup, "apagar todos os itens") chama só `IdKeyedMemories::invalidate`, que também avisa os outros processos. Molde: `alerts::memory::AlertMemory`. `static` continua valendo para regex, cliente HTTP, catálogo imutável, guarda de recurso do processo e estado chaveado por nome fixo.
      - **O instante entra como parâmetro (`now`) na decisão**; `Utc::now()`/`Instant::now()` ficam na borda (controller, rotina, quem faz E/S). Decisão pura recebe os dados já carregados, e uma função fina busca e grava — assim TTL, tolerância e janelas são testados sem `sleep`.
      - **Não** se cria repositório por agregado sobre o banco: `C: ConnectionTrait` já é a porta, e o SQLite da suíte é o adaptador que prova a paridade com o PostgreSQL.
    - **Clean Code & Programação Defensiva**:
      - Erros devem ser tipados e propagados com `AppResult<T>` / `AppError`, nunca suprimidos nem transformados em `unwrap()` soltos em caminhos de produção.
      - No TypeScript: utilize tipagem forte, programação defensiva e evite `any` ou type-assertions forçadas (`as unknown as ...`).

11. **Princípio DRY (Don't Repeat Yourself) & Reutilização Canônica**:
    - **Proibição Estrita de Duplicação de Código (DRY Absoluto)**:
      - Nunca reimplemente funções utilitárias de formatação, cálculo numérico, conversão de unidades ou parsing se já existirem no repositório.
      - Antes de criar qualquer nova função utilitária ou rotina de suporte, o agente **DEVE** inspecionar os módulos canônicos existentes (`grep_search` ou leitura dos módulos centrais).
    - **Backend (Rust)**:
      - **Métricas e Sondas de Rede (`backend/crates/core/src/network_tools/`)**:
        - Sockets ICMP DGRAM, envio de pacotes, cálculo de RTT, estatísticas de perdas e jitter pertencem exclusivamente a `network_tools::icmp_probe` (`probe_icmp`, `create_icmp_client`, `calculate_jitter`, `duration_to_ms`, `round_two`).
        - Nunca instancie sockets de rede brutos/DGRAM ou HTTP clients repetidamente dentro de loops iterativos (ex: loops de sequência em traceroute, scans de porta). Reutilize o cliente/socket ao longo de toda a varredura ou hop.
        - Conversões de `Duration` para milissegundos com precisão decimal devem obrigatoriamente usar `duration_to_ms(duration)`.
        - Sondas TCP pontuais devem usar exclusivamente `network_tools::tcp_probe::probe_tcp`.
        - Sondas UDP com payloads conhecidos devem usar `network_tools::udp_probes::probe_for`.
      - **Tratamento e Propagação de Erros**:
        - Utilize os tipos centrais `AppError` e `AppResult<T>` (`crates/core/src/shared/errors.rs`). Jamais crie tipos ad-hoc de erro redundantes onde os existentes cobrem a semântica.
    - **Frontend (Flutter / Dart)**:
      - **Formatadores Centralizados (`frontend/lib/core/utils/formatters.dart`)**:
        - Toda exibição de dados — bytes (`formatBytes`, `formatBinaryBytes`, `formatDecimalBytes`), taxas de rede (`formatBps`, `formatLinkSpeed`), latências (`formatLatency`), datas e horários (`formatDate`, `formatDateTime`, `formatShortDateTime`, `formatClockTime`, `formatRelativeTime`, `formatTimeSpan`) — **DEVE** ser importada de `package:netmonitor_app/core/utils/formatters.dart`.
        - É expressamente proibido duplicar formatadores locais ou parsers JSON ad-hoc fora dos utilitários canônicos (`test/conventions/solid_dry_conventions_test.dart` valida).
      - **Providers Riverpod & Serviços de API**:
        - Requisições HTTP a um mesmo domínio ou recurso devem residir exclusivamente nos seus respectivos providers/serviços (`features/*/providers/`), usando `apiClientProvider`. Não faça chamadas HTTP duplicadas diretamente em widgets.

12. **Acessibilidade, Alto Contraste & Proibição Estrita de Branco/Cinza Desbotado**:
    - **Proibição de Contrastes Baixos (Branco e Cinza)**: É expressamente proibido utilizar combinações visuais que resultem em baixo contraste e prejudiquem a legibilidade, tais como textos ou chips cinzas sobre fundos brancos/cinzas, `bg-surface-variant` associado a textos claros, e classes como `text-medium-emphasis` em textos essenciais ou informativos.
    - **Cores Semânticas e Vivas**: Chips, badges, alertas e indicadores visuais devem utilizar cores semânticas bem contrastadas (`primary`, `secondary`, `info`, `warning`, `success`, `error`) e evitar chips cinzas desbotados (`color="default"`).
    - **Superfície Limpa dos Cards**: Os containers e cards devem adotar o fundo padrão da superfície do tema (`surface`), bordas nítidas e contraste consistente tanto no tema claro quanto no tema escuro.
    - **Um padrão de superfície só** (`lib/theme/app_theme.dart` e `lib/shared/widgets/`): card de página é `SectionCard` / `Card(elevation: 2)`; painel dentro de outro card ou diálogo é `NestedPanel`; card clicável é `ChoiceCard`; canto padrão `AppTheme.borderRadius`.
    - **Cor de plugin é fixa — não alterar**: tudo o que vem de plugin usa o token de tema `plugin` (`SemanticTone.plugin` / `context.semanticColors.plugin` em `lib/theme/app_theme.dart`): a aba **Plugins** e as abas que só existem por causa de um plugin, como **Clientes Wi-Fi** em `/devices/{id}`. As abas nativas do equipamento ficam em `primary`. É decisão de produto, para o operador separar o que é do equipamento do que é extensão: não troque por `primary`, não reaproveite o token para outra coisa, e aba nova alimentada por plugin entra com ele.



13. **Arquitetura Modular — Áreas do Produto ([ADR 017](docs/adr/017-arquitetura-modular.md))**:
    - **Quatro áreas, nenhuma a mais:** Núcleo (sempre ligado), Rede, Servidores
      e VPN. O catálogo de o que pertence a cada uma está no ADR; feature nova
      **declara a sua área** no registro correspondente (menu, rota, widget,
      ferramenta da IA, modelo de regra ou de tarefa, aba de configuração, etapa
      do onboarding).
    - **Nenhum `if área` fora dos registros.** A área é consultada por quem monta
      o menu, as rotas, o catálogo e as rotinas — nunca espalhada em componentes
      e serviços.
    - **Ligar ou desligar a área não é controle de acesso.** A API continua
      montada; quem autoriza é o papel. O papel vale **por área** ([ADR
      019](docs/adr/019-papel-por-area.md)): o administrador vale em todas; no
      Núcleo vale o papel global; em cada área, o papel atribuído a ela ou
      nenhum (sem acesso). A regra mora em `netmonitor_core::roles::AreaAccess`
      e é aplicada no guard único da API, no SSE (`EventAudience`), na IA
      (`ToolPolicy::with_access`) e no Web Push — rota ou evento novo de área
      entra nos prefixos do `AreaPolicy` dela, nunca num `if` próprio.
    - **Desligar uma área nunca apaga dado e nunca para monitor.** Só esconde e
      pausa as rotinas próprias dela.
    - **Fronteira de dependência:** o núcleo (`crates/core`, `crates/nucleo`)
      não depende de área e uma área não depende de outra nem do `nucleo` — o
      `Cargo.toml` de cada crate garante, e `tests/conventions/architecture.rs`
      guarda o que o compilador não vê (os manifestos, o ponto de montagem e
      um consumidor por área). A conversa é por trait do `core`
      (`MonitorChecker`, `MonitorGroup`, `Routine`/`RetentionJob`,
      `Classifier`, `AiToolHandler`, `AgentCommandHandler`/`Dispatcher`,
      `HostDocker`, `DeviceAccess`, `AreaPolicy`) ou pelo `CentralServices`
      da área. Só o ponto de montagem (`src/app.rs`, `src/registries.rs`,
      `src/initializers/`) nomeia crate de área. Não há exceções, e não se
      cria nenhuma.
    - **Reconstrução no lugar, sem reescrita:** um PR de extração só move código
      e inverte dependências; mudança de comportamento vai em PR separado. A
      ordem das fases está no roadmap da arquitetura modular.

14. **Padrões de UX e Comportamento em Formulários & Ações Assíncronas**:
    - **Prefixo de caminho local sempre com barra final:** campos de subpasta sob uma raiz fixa (ex.: `storage_form_sheet.dart`) devem formatar o `prefixText` sempre terminando em `/` (`/data/storage/`) com `FloatingLabelBehavior.always`, evitando colagem visual (`/data/storagedatabases`) e validando inline barra inicial/`..` sem relaxar a barreira de path traversal do backend. Na exibição do caminho resolvido (`views/storages.rs`), preservar a barra inicial de caminhos absolutos Unix.
    - **Nova execução limpa o aviso de falha anterior na hora:** ao iniciar um novo backup ou job assíncrono (`running`), ocultar imediatamente o `lastBackupError` anterior e trocar o selo/ícone de `Último falhou` (`error`) para `Em andamento` (`info`) — nunca mostrar erro antigo junto com o progresso da nova execução, nem duplicar o mesmo erro no card e no banner do job (`database_presentation.dart`, `databases_backup_tab.dart`, `backup_page.dart`).
    - **Padrões prontos para uso (defaults inteligentes) em configuração de backup:** ao criar uma configuração de backup (`database_connection_form_sheet.dart`, `backup_page.dart`), pré-selecionar o primeiro destino de armazenamento disponível (inclusive quando carregado assincronamente) e deixar o **Backup automático** ligado por padrão. Se não houver destino selecionado, desabilitar o switch com explicação clara e nunca enviar `backupEnabled: true` sem destino.
    - **Seleção assistida em integrações conectadas (estilo Dokploy):** sempre que houver integração ativa (ex.: GitHub App no assistente de deploy contínuo), listar os repositórios automaticamente com filtro em tempo real (`deploy_repository_picker.dart`, `GET /api/deploys/github/repositories`), preenchendo nome, projeto, arquivos compose, branch padrão e modelos `.env.example`/`.env.*` no editor estruturado do passo 3 (`deploy_env_editor.dart`, `discovery.rs`) — mantendo digitação manual apenas como fallback.
    - **`AppDropdownFormField` com valor atualizado programaticamente:** como `DropdownButtonFormField.initialValue` só é lido no primeiro build do `FormField`, passe `key: ValueKey(valorResolvido)` sempre que o valor puder mudar por carregamento assíncrono ou pré-seleção automática.

## Pós-treinamento da IA — mora em outro repositório

O pós-treinamento dos modelos do NetMonitor (fine-tune, calibração, critérios,
benchmark e seleção de modelo, datasets de treino e de avaliação, receitas,
notebooks e resultados) acontece no **Laya-tuning**, em
`D:\Projetos\Master sistemas\opensource
et-monitor-ia-decisao-tuning`
(o `README.md` e o `AGENTS.md` de lá explicam como rodar).

- **Pedido de conteúdo para o pós-treinamento** — dataset, exemplo de treino,
  receita, rodada de benchmark, comparação de modelos, resultado de um ajuste —
  é atendido **lá**: leia e escreva naquele repositório, não neste.
- **Daqui saem só os insumos:** a exportação dos dados do Assistente
  (`crates/assistant/src/data_export/`, Configurações → Inteligência artificial
  → Dados do Assistente), o contrato do chat (`backend/contracts/ai_chat.json`)
  e o das decisões. O Laya-tuning trata este repositório como **somente
  leitura** e copia os contratos (o `sync-check` de lá avisa quando ficam
  desatualizados).
- Não crie pipeline de treino, dataset nem script de fine-tune neste
  repositório.

## Limpeza (CLEAN UP) — não deixe lixo para trás

Builds de Rust, imagens Docker e worktrees acumulam rápido e já encheram o disco. Todo agente limpa o que ele mesmo criou, sem acumular.

- **Ao terminar uma tarefa**, remova o que você gerou: worktrees (`git worktree remove <caminho>` + `git worktree prune`), branches temporárias já mescladas ou descartadas, arquivos em `tmp/`, containers e imagens de teste, binários e dumps avulsos.
- **Rust (`sccache` global + `target/`):** esta máquina usa `sccache` global em `D:\.dev-cache\sccache` (`~/.cargo/config.toml` com `incremental = false`, `debug = "line-tables-only"` e `debug = 0` nas deps). **Não** desligue `sccache` (`RUSTC_WRAPPER=""`), **não** ligue `CARGO_INCREMENTAL=1` sem necessidade e **não** compartilhe um `CARGO_TARGET_DIR` único entre projetos ou agentes em paralelo (causa trava de `.cargo-lock`). Quem criar um `CARGO_TARGET_DIR` próprio/temporário (ou worktree) apaga-o ao terminar; se `target/` passar de ~10 GB ou o disco tiver menos de ~15 GB livres, rode `cargo clean` (ou `D:\.dev-cache\scripts\dev-cache-janitor.ps1 -Execute`) — com o `sccache`, a recompilação seguinte é rápida.
- **Flutter (`build/` e `.dart_tool/flutter_build/`):** `.dart_tool/flutter_build/` acumula hashes indefinidamente e `build/test_cache/` cresce rápido; use `D:\.dev-cache\scripts\dev-cache-janitor.ps1 -Execute` (mantém os 2 hashes mais recentes e respeita builds ativos). `GRADLE_USER_HOME` já está centralizado em `D:\.dev-cache\gradle` com expiração automática.
- **Docker:** limpe só o que você criou (`docker builder prune`, `docker image prune`, `docker rm` dos containers de teste). **Nunca** rode `docker system prune -a --volumes` sem perguntar: volumes guardam dados de banco.
- **Nunca apague** dados do usuário, volumes de banco, `.env`, `storage/`, backups ou arquivos não versionados que você não criou.
- No relatório final, diga o que foi limpo e quanto espaço liberou (quando medido); se deixou algo de propósito, diga o quê e por quê.