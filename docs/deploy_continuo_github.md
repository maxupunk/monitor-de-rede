# Deploy contínuo (GitHub → NetMonitor → servidor)

> A decisão de arquitetura está no [ADR 021](adr/021-deploy-continuo-pelo-agente.md).
> Para configurar na ordem, com cada passo conferido:
> [passo_a_passo_deploy_continuo.md](passo_a_passo_deploy_continuo.md).
> Este documento é o guia: como funciona, como configurar e o que cada tela faz.
> Ele substitui a especificação inicial: as decisões abaixo saíram da revisão
> com o time (aprovação em produção, `.env` na central, raiz única no agente,
> OIDC, rollback que avisa sobre o banco).

## 1. Em uma frase

> **Padrão desde 2026-11-09: o servidor compila** ([ADR 023](adr/023-compilacao-no-servidor.md)).
> Você dá push; o GitHub App avisa a central (assinado); o **agente** compila
> no builder BuildKit dedicado, a imagem vai para o **registry da central**
> ([ADR 022](adr/022-registry-proprio.md)), é analisada contra
> vulnerabilidades e o deploy segue a fila abaixo — sem workflow no
> repositório, sem ghcr.io e sem minutos do Actions. Na aplicação, "Quem
> compila?" escolhe entre **NetMonitor** e **GitHub Actions**; o resto deste
> guia descreve o modo GitHub Actions, que continua valendo.
>
> ```text
> git push ─▶ GitHub App (X-Hub-Signature-256) ─▶ POST /api/deploy-hooks/github-app
> Central: compilação na fila ─▶ ImageBuild no agente (clone · teste · buildx --sbom)
>        ─▶ ImageExport (ponte) ─▶ registry (/v2) ─▶ varredura OSV ─▶ deploys dos alvos
> Deploy: política do alvo (CVE, origem) ─▶ ImageImport (docker load) ─▶ up --pull never
> ```
>
> No agente: acrescente `build` ao `AGENT_ALLOW` (o agente local da central já
> vem com ela). Limites do builder: `AGENT_BUILD_CPUS` (padrão: todos os
> núcleos menos um) e `AGENT_BUILD_MEMORY` (ex.: `4g`). Segredos de build
> (token do npm, por exemplo) ficam no menu do cartão da aplicação e chegam
> ao Dockerfile por `RUN --mount=type=secret,id=NOME`.

No modo **GitHub Actions**, o **GitHub** compila e publica as imagens no ghcr.io com a tag do commit; a
**central** decide quando e onde elas entram no ar (aprovação, janela de
manutenção, backup, fila, canário, rollback); o **agente** que já está no
servidor aplica — sem SSH, sem porta aberta, sem compilar nada no servidor.

```text
GitHub Actions ── build + push (ghcr.io, tag = SHA) ── POST /api/deploy-hooks/github
                                                         (token OIDC do próprio GitHub)
                                                                    │
Central ── aprovação? janela? fila? canário? ── backup do banco ── StackDeploy ──▶ agente
   ▲                                                                                │
   └──── SSE: etapa e console ao vivo ◀── git fetch (SHA) · .env 0600 · pull · up --wait
                                              └─ falhou? a central pede a versão anterior
```

## 2. Vocabulário

| Termo | O que é |
|---|---|
| **Aplicação** | Um repositório do GitHub (`dono/repo`): de onde vêm o compose e as imagens. |
| **Alvo** | Onde a aplicação roda: um agente, um projeto compose e a branch (`main`) ou padrão de tag (`v*`) que o alimenta, com a política. Uma aplicação pode ter vários (homologação, produção, cliente B). |
| **Deploy** | Cada pedido, do aviso do GitHub (ou do clique) até a conclusão, com o console inteiro. |
| **Versão do `.env`** | Cada `.env` salvo para um alvo. Fica cifrado; o deploy registra qual usou. |

## 3. Configurando (uma vez)

### 3.1 No servidor (agente)

1. Libere o deploy na política local: acrescente `deploy` ao `AGENT_ALLOW`
   (no agente local da central, `LOCAL_AGENT_ALLOW` — já vem ligado).
2. A raiz das stacks é um volume montado em `/stacks` (`- netmonitor-stacks:/stacks`).
   As instalações novas já montam, e o agente descobre sozinho o caminho dele
   no host; em agentes antigos, recrie com o compose atualizado.
3. Agente instalado por systemd precisa do `git` no host.

A tela **Deploys → Automatizar deploy** checa tudo isso antes de salvar e diz o
que falta em cada item (agente, permissão, diretório, git, compose, disco,
healthchecks, projeto em outro diretório).

### 3.2 Na central

**Deploys → Conexões → Conectar GitHub** (recomendado): a central cria um
**GitHub App** privado na sua conta ou organização. Você confirma no GitHub,
escolhe os repositórios e volta — sem copiar token. Marque "deixar o NetMonitor
abrir o PR do workflow" para a central colocar o workflow no repositório por
você (por PR, nunca direto na branch padrão). A chave do app fica cifrada na
central; o servidor recebe, a cada deploy, um token de **uma hora**, só de
leitura e só daquele repositório.

**Imagens privadas no ghcr.io** ainda pedem um token **clássico** com
`read:packages` (Conexões → Novo token; o link já abre o GitHub com o escopo
marcado): o ghcr.io não aceita token fine-grained nem o do GitHub App. Imagens
públicas dispensam. Sem conexão, o mesmo token com `repo` também lê repositório
privado.

**Automatizar deploy** (ou o botão do mesmo nome em cada projeto da aba Docker →
Compose), em três passos:

1. **De onde vem** — com o GitHub conectado, escolha o repositório da lista: a
   central lê o compose e **preenche sozinha** os arquivos, as imagens que o
   GitHub compila e a variável da tag, e avisa o que falta no compose (serviço
   com `build:` sem `image:` publicada, imagem fora do ghcr.io). Sem conexão,
   digite `dono/repo` e use o botão de varinha para ler o compose de um
   repositório público.
2. **Onde roda** — servidor, projeto compose, branch/tag (escolhida da lista do
   repositório; o padrão dele já vem marcado), aprovação, janela de manutenção,
   backup do banco antes, rollback automático, e a checagem de prontidão.
3. **Variáveis** — o `.env` de produção (opcional agora).

No fim, a tela abre **Ligar o GitHub**.

### 3.3 Ligar o GitHub

A tela confere o repositório e mostra, em uma lista: se o workflow está lá (e
igual ao gerado), se há PR do NetMonitor esperando merge e como foi o último
build no Actions.

1. **Endereço público da central**: vem preenchido com o endereço da aba; troque
   se você acessa por IP interno (a tela avisa: o GitHub não alcança rede
   local). Ele vai escrito no workflow — criar a variável `NETMONITOR_URL` no
   repositório passou a ser opcional (ela tem precedência, para trocar sem
   editar o arquivo).
2. **Abrir o PR com o workflow** (com a conexão que pode escrever) — ou, sem
   ela, "Copiar o YAML" / "Criar no GitHub". O workflow:
   - roda nas branches/tags dos alvos;
   - compila cada imagem com cache do GitHub e publica com a tag `${{ github.sha }}`;
   - pede o token OIDC (`id-token: write`, `audience` desta central) e avisa a
     central. Nada do evento é interpolado dentro de `run:` — entra por `env:` e
     o JSON sai do `jq`.
3. No `docker-compose.yml`, cada serviço compilado aponta para a imagem
   publicada: `image: ghcr.io/<dono>/<nome>:${IMAGE_TAG:-latest}`. O `build:`
   pode ficar para o desenvolvimento local; no servidor o compose roda com
   `--no-build`.

Nenhum segredo vai para o GitHub.

## 4. O que acontece num deploy

| Etapa | Onde | O quê |
|---|---|---|
| Aprovação | central | Alvo com aprovação espera um administrador da área Servidores. A tela mostra os commits entre a versão no ar e a nova (API do GitHub) e oferece **Publicar agora** ou **Publicar na janela**. A notificação (Web Push) tem o botão "Revisar e publicar", que abre essa tela. |
| Janela | central | Fora da janela, o deploy aprovado fica `agendado` e entra na fila quando ela abre. "Publicar agora" ignora a janela. |
| Fila | central | Um deploy por alvo. Na estratégia "um de cada vez", o alvo seguinte só roda se o anterior subiu saudável. Agente desconectado: espera 10 min. |
| Backup | central (ADR 013) | Se o alvo tem conexão de banco, o dump roda antes e o deploy só segue se ele terminou bem. |
| Repositório | agente | `git fetch --depth 1` do SHA exato, checkout; o token só no ambiente do processo. |
| Variáveis | agente | `.env` da versão escolhida, gravado de forma atômica, `0600`. |
| Imagens | agente | `docker compose pull` com login temporário no registry. |
| Subir | agente | `up --detach --no-build --remove-orphans --wait`: o próprio compose espera os healthchecks. Falhou? As últimas linhas dos serviços que caíram vão ao console. |
| Limpeza | agente | Só depois do sucesso: remove tags antigas das imagens da stack, guardando as últimas N para o rollback. |
| Rollback | central → agente | Com rollback automático, a central pede ao agente a versão anterior — commit, tag **e** `.env`. O deploy termina `revertido`, com o aviso de que o banco pode estar à frente e, havendo backup, o botão para restaurar a cópia feita antes. |

Um push novo **substitui** os deploys ainda pendentes do mesmo alvo. Reexecutar
o workflow de uma versão que já está no ar (ou na fila) não cria outro deploy.

## 5. As telas

- **Deploys** (menu Servidores): números do dia, aviso de aprovações
  pendentes, um cartão por aplicação com uma linha por alvo (servidor, branch,
  aprovação, janela, versão no ar) e os deploys recentes.
- **Deploy (console)**: etapas, console ao vivo, commits (na aprovação),
  aprovar/recusar/cancelar, "Restaurar esta versão" e a restauração do banco.
- **Variáveis**: modo lista (busca, olho para segredos) ou texto bruto;
  **Revisar mudanças** mostra só os nomes que entram, mudam e saem; **Salvar
  para o próximo deploy** ou **Salvar e aplicar agora**; histórico de versões.
- **Publicar**: republicar a versão no ar (depois de mudar variáveis) ou
  escolher outra; agora ou na janela.
- **Histórico** do alvo.

## 6. Quem pode o quê

| Ação | Papel |
|---|---|
| Ver deploys, console e histórico | qualquer papel com acesso à área Servidores |
| Cadastrar, aprovar, publicar, restaurar, abrir/salvar `.env` | administrador da área Servidores (ADR 019) |
| Conectar o GitHub, listar repositórios, ler o compose, abrir o PR | administrador da área Servidores |
| A IA (`get_deploys`, `get_deploy_log`, `get_builds`, `get_build_log`) | quem tem a área; `deploy_action` só administrador, **sempre** com confirmação |

Toda mudança vai à auditoria (recurso "Deploy contínuo"), inclusive a abertura
do `.env`.

## 7. Limites conhecidos

- Serviço sem healthcheck só é conferido como "de pé".
- `container_name` fixo implica alguns segundos fora do ar a cada troca.
- O rollback não desfaz migrations: por isso o backup antes e o aviso.
- Aplicações com URL embutida no build do frontend precisam de uma imagem por
  cliente; a saída é ler a configuração em tempo de execução (é o que o SGCv4
  passa a fazer).

## 8. Referência técnica

| Peça | Onde |
|---|---|
| Contrato do fio (`StackDeployRequest`, `StackChunk`, validação) | `backend/crates/agent-protocol/src/docker/stacks.rs` |
| Execução no agente (git, `.env`, registry, compose, limpeza, prontidão) | `backend/crates/servers/src/docker/stacks/` |
| Domínio na central (fila, aprovação, OIDC, rollback, SSE, IA) | `backend/crates/servers/src/deploys/` |
| GitHub (app pelo manifest, descoberta, compose, PR) | `backend/crates/servers/src/deploys/github/`, `deploys/access.rs`, `deploys/connections.rs` |
| Rotas | `backend/crates/servers/src/controllers/deploys.rs` (`/api/deploys`, `/api/deploy-hooks/github`) e `deploy_github.rs` (`/api/deploys/github/…`) |
| Tabelas | `backend/crates/servers/src/migrations/m20261108_000001_deploys.rs` |
| Tela | `frontend/src/pages/deploys/`, `frontend/src/components/deploys/`, `frontend/src/stores/deploys.ts` |

Variáveis de ambiente: `AGENT_STACKS_DIR` (agente; `/stacks` na imagem,
`/srv/netmonitor/stacks` nativo) e `DEPLOY_OIDC_AUDIENCE` (central, padrão
`netmonitor-deploy`).

---

## 9. Runners do GitHub (self-hosted)

> Decisão de arquitetura no [ADR 029](adr/029-runners-github-pelo-agente.md).

O NetMonitor pode provisionar **runners self-hosted do GitHub Actions** nos servidores conectados pelo agente, executando os jobs na sua própria infraestrutura para economizar minutos do GitHub. Cada runner roda como um container **efêmero** (um job e destruído com `AutoRemove`), isolado na rede `netmonitor-runners` (sem ICC, sem `docker.sock`, sem bind do host e sem privilégio), autenticado por **configuração JIT** de uso único emitida pela central.

### 9.1 Conceder `Administration: Read & write` ao GitHub App

A emissão da configuração JIT (`generate-jitconfig`) e a conferência de proteção contra forks exigem a permissão **Administration: Read & write** no GitHub App da central:

- **Conexão nova**: ao criar o GitHub App pelo assistente da central, marque a opção para permitir o gerenciamento de runners (`allow_runners`).
- **Conexão já existente**:
  1. Abra a página de permissões do app em `https://github.com/settings/apps/<slug>/permissions` (ou na organização, `https://github.com/organizations/<org>/settings/apps/<slug>/permissions`).
  2. Em **Repository permissions**, altere **Administration** para **Read and write** e salve.
  3. Aceite a solicitação de novas permissões na instalação do app (o link também aparece na tela **Runners do GitHub**).
  4. De volta ao NetMonitor, clique em **Já concedi, conferir** (ou aguarde o retorno automático via `setup_on_update`) para atualizar `can_manage_runners`.

### 9.2 Liberar o agente no servidor

A permissão `runner` fica **fora do padrão** (inclusive no agente local da central) porque executa código de workflows no host. No servidor escolhido, habilite a permissão na política local (e, se usar imagem customizada, libere-a em `AGENT_RUNNER_IMAGES`):

```bash
AGENT_ALLOW=read,lifecycle,monitor,runner
# Opcional (vazio = só a imagem oficial ghcr.io/actions/actions-runner):
AGENT_RUNNER_IMAGES=ghcr.io/actions/actions-runner
```

Reinicie o agente após alterar o ambiente. O agente só aceita imagens cujo repositório conste em `AGENT_RUNNER_IMAGES`.

Os limites operacionais — quantidade máxima de runners simultâneos no servidor (padrão `2`, até `32`) e tetos opcionais de CPU e memória por runner — são configurados direto na tela **Servidores → Runners do GitHub → Limites por servidor** (ou em **Configurações → Servidores**), sem editar `.env` nem reiniciar o agente. Reduzir um limite não interrompe runners em execução: como são efêmeros, o supervisor apenas deixa de abrir novos até a contagem caber no novo teto.

### 9.3 Criar o pool no assistente (4 passos)

Acesse **Servidores → Runners do GitHub** (`/deploys/runners`) e clique em **Novo pool**:

1. **Servidor**: escolha um agente online com Docker e permissão `runner` (agentes inelegíveis mostram o motivo e o trecho de `AGENT_ALLOW` pronto para copiar).
2. **Repositório**: selecione a conexão GitHub App com `can_manage_runners` e escolha o repositório.
3. **Rótulos e capacidade**: defina nome do pool, rótulos extras além de `self-hosted` e `netmonitor` (ex.: `linux-x64`), quantidade desejada de runners prontos (padrão `1`, respeitando o limite configurado para o servidor) e limites de CPU/memória (ajustáveis na própria etapa via **Ajustar limites**). Em repositório público, o cache de ferramentas (`tool_cache`) fica bloqueado.
4. **Conferência**: a tela executa a checagem ao vivo (`POST /api/deploys/runners/github/readiness`) com ações corretivas item a item. Em **repositório público**, exige obrigatoriamente:
   - aprovação de PRs de fork configurada como `all_external_contributors` (ajustável em um clique pelo botão na própria conferência);
   - marcação do termo de ciência (registrado na auditoria).

O botão **Criar** só é liberado sem nenhum item em estado `error`. Depois de criado, o card acompanha o ciclo (`Iniciando…` → `Aguardando jobs` → `Em job`) em tempo real pelo SSE `deploys:runner-pool`, sem polling.

### 9.4 Ativar nos workflows e voltar ao GitHub-hosted

Os workflows suportados (`.github/workflows/ci.yaml` nos jobs `rustfmt`, `clippy`, `test-sqlite` e `frontend`, e `.github/workflows/android-apk.yml` no job `build`) usam opt-in pela variável de repositório **`NETMONITOR_RUNNER_LABELS`**:

1. No GitHub, abra **Settings → Secrets and variables → Actions → Variables → New repository variable**.
2. Crie a variável:
   - **Name**: `NETMONITOR_RUNNER_LABELS`
   - **Value**: `["self-hosted","netmonitor"]` (ou copie o snippet exibido no card do pool).

Os workflows mantêm PRs de forks sempre em `ubuntu-latest`, e o `android-apk.yml` instala o Android SDK automaticamente com `android-actions/setup-android` apenas quando `runner.environment == 'self-hosted'`. Jobs que dependem de Docker (`test-postgres`, `docker-build`, `docker-images`) continuam no GitHub-hosted na v1.

**Para voltar imediatamente ao GitHub-hosted**: apague ou esvazie a variável `NETMONITOR_RUNNER_LABELS` no repositório. Os novos runs passam a rodar em `ubuntu-latest` na hora (jobs já enfileirados para `self-hosted` aguardam até 24 h ou podem ser cancelados e reexecutados).

### 9.5 Isolamento de rede recomendado no host (`DOCKER-USER`)

A rede `netmonitor-runners` bloqueia comunicação entre containers (`enable_icc=false`), mas o container ainda precisa alcançar a internet (`github.com`) pela bridge e, por padrão no Docker, poderia alcançar IPs da LAN privada do host. Como o agente não altera o firewall do sistema, recomenda-se aplicar no host regras na cadeia `DOCKER-USER` bloqueando acesso dos containers da sub-rede `netmonitor-runners` às faixas privadas (ajuste `SUBNET` para a sub-rede atribuída à bridge `netmonitor-runners` via `docker network inspect netmonitor-runners`):

```bash
SUBNET="$(docker network inspect netmonitor-runners -f '{{(index .IPAM.Config 0).Subnet}}')"
sudo iptables -I DOCKER-USER -s "$SUBNET" -d 10.0.0.0/8 -j DROP
sudo iptables -I DOCKER-USER -s "$SUBNET" -d 172.16.0.0/12 -j DROP
sudo iptables -I DOCKER-USER -s "$SUBNET" -d 192.168.0.0/16 -j DROP
sudo iptables -I DOCKER-USER -s "$SUBNET" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
```

> A regra `ESTABLISHED,RELATED` inserida por último fica no topo da cadeia, permitindo o retorno de conexões de saída para a internet enquanto bloqueia novas conexões originadas pelos runners para a rede interna.

### 9.6 Diagnóstico e configuração pela IA / MCP

O catálogo canônico expõe duas ferramentas para o chat da IA e para agentes externos via MCP ([`docs/mcp.md`](mcp.md)):

- **`get_ci_runners`** (escopo `deploys:read`): retorna a versão da central, os limites configurados por servidor, o teto local ao vivo de cada agente (`agentCeiling`), os pools/runners e uma lista de achados (`findings`) com causa e correção — diferenciando explicitamente agente local da central de **agente remoto** (o `.env` da central não vale para agentes remotos; qualquer ajuste de ambiente ou atualização de imagem/binário de um agente remoto precisa ser feito no próprio servidor remoto).
- **`ci_runner_action`** (escopo `deploys:write`, somente administrador, auditada): permite ajustar limites por servidor (`set_host_limits`), atualizar pool (`update_pool`), retomar pool em erro (`resume_pool`, o mesmo que clicar em **Retomar** na tela) e pedir parada de um runner vivo (`stop_runner`).

---

## 10. Atualizar containers pelo CI (ADR 030)

> Decisão de arquitetura no [ADR 030](adr/030-atualizacao-de-imagens.md).

Para containers que **não** pertencem a um alvo de deploy contínuo (compose fora de `AGENT_STACKS_DIR`, `docker run` ou imagens com tag móvel como `:latest`), o NetMonitor verifica periodicamente se o digest remoto da tag mudou e permite atualizar **manualmente** (container, projeto ou servidor inteiro) ou **automaticamente a partir do CI** (ou do push no registry próprio).

### 10.1 Como funciona a autorização (`auto_ci`)

1. Na aba **Docker → Atualizações** (`/docker/updates`), abra o menu do container, do projeto ou do servidor e clique em **Política…**.
2. Selecione o modo **`auto_ci`** (Atualizar pelo CI), informe o repositório GitHub autorizado (`dono/repo`), opcionalmente a branch/ref (`githubRef`), janela de manutenção, aprovação e credencial de registry (se a imagem for privada).
3. Quando o workflow terminar o `push` da imagem, ele chama `POST /api/deploy-hooks/github/images` apresentando um token **OIDC** emitido pelo próprio GitHub (`id-token: write`, `audience=netmonitor-deploy`), sem nenhum segredo estático salvo no repositório.
4. O token OIDC **não escolhe servidor nem container**: a central casa a imagem recebida apenas com containers cuja política efetiva seja `auto_ci` para aquele repositório e `ref`, confere o digest no registry por `HEAD` sem cache e executa o recreate com healthcheck (90 s) e rollback automático no agente (`update`). Eventos `pull_request` nunca disparam atualização.

### 10.2 Snippet do workflow no GitHub Actions

A própria tela de política gera o trecho preenchido (`GET /api/docker/updates/workflow?image=`). Exemplo com `NETMONITOR_URL` (variável do repositório com precedência sobre a URL padrão da central):

```yaml
  netmonitor-update:
    needs: build            # o job que fez o push (docker/build-push-action expõe outputs.digest)
    runs-on: ubuntu-latest
    if: github.event_name == 'push' || github.event_name == 'workflow_dispatch'
    permissions:
      id-token: write
      contents: read
    steps:
      - name: Atualizar containers no NetMonitor
        env:
          NETMONITOR_URL: ${{ vars.NETMONITOR_URL || 'https://central.exemplo.com' }}
          IMAGE: ghcr.io/${{ github.repository }}:latest
          DIGEST: ${{ needs.build.outputs.digest }}
        run: |
          set -euo pipefail
          TOKEN=$(curl -fsS -H "Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
            "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=netmonitor-deploy" | jq -r .value)
          BODY=$(jq -n --arg image "$IMAGE" --arg digest "${DIGEST:-}" \
            '{images: [{image: $image} + (if $digest == "" then {} else {digest: $digest} end)]}')
          curl -fsS --retry 3 -X POST "$NETMONITOR_URL/api/deploy-hooks/github/images" \
            -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d "$BODY"
```

No job `build`, exponha o digest publicado em `outputs: { digest: ${{ steps.push.outputs.digest }} }`.

### 10.3 Proteção soberana no container e exclusões

- **`com.netmonitor.update=disabled`**: impede qualquer verificação ou atualização automática/manual do container (a central nunca sobrescreve a label do host).
- **`com.netmonitor.update=notify`**: mantém a verificação e os avisos, mas bloqueia atualizações automáticas (`auto` e `auto_ci`).
- Containers marcados com `com.netmonitor.protected=true`, o próprio container da central e projetos já gerenciados por **Deploys** (`managed_by_deploy`) nunca são atualizados por este fluxo.

### 10.4 Disparo automático pelo registry próprio (`/v2`)

Quando uma imagem hospedada no **registry próprio da central** ([ADR 022](adr/022-registry-proprio.md)) recebe um novo push que move a tag (`catalog::set_tag`), a central dispara automaticamente as políticas `auto` e as políticas `auto_ci` sem repositório GitHub fixado — sem precisar de workflow nem de segredo adicional. Configure o host do registry próprio em **Configurações → Servidores → Atualização de imagens** (`internalRegistryHosts`).
