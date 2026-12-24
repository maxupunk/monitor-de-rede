# ADR 032 — Limpar o resíduo de um projeto compose

## Status

**Aceito** (2026-12-07). Estende o [ADR 011](011-agente-remoto.md) (agente só
de saída, política local soberana, enum fechado), o
[ADR 014](014-docker-local-pelo-agente.md) (Docker de todo host pelo agente,
containers protegidos), o [ADR 026](026-mover-projeto-entre-servidores.md)
(auxiliar sem rede com a imagem `netmonitor-rsync` entregue pela central) e o
[ADR 030](030-atualizacao-de-imagens.md) (imagem compilada no servidor).
`PROTOCOL_VERSION` 11 → **12**.

## Contexto

Muitos projetos chegam ao servidor como um clone do repositório: o compose de
produção usa só imagens prontas (o CI publica no GHCR e o servidor faz
`docker compose pull`), mas a pasta continua com o código-fonte, o `.git`, o
`node_modules`. É código de terceiro (ou do próprio cliente) parado no disco
de um servidor que não precisa dele: superfície de vazamento e espaço.

Limpar isso à mão é arriscado: o compose monta arquivos da pasta
(`./docker/nginx`, `./docker/api-entrypoint.sh`), lê `.env` e `env_file`, e um
serviço que ainda tem `build:` não sobe mais sem o código. A pasta também está
**fora** de `AGENT_STACKS_DIR` — e até aqui o agente só escrevia lá dentro.

## Decisão

### 1. Operação fechada nova, permissão própria fora do padrão

`DockerCall::ProjectPrunePlan` (a prévia) e `DockerCall::ProjectPrune` (a
limpeza), as duas sob a permissão **`cleanup`**, fora do padrão de
`AGENT_ALLOW` — inclusive a prévia, que lê a pasta de um projeto no disco do
host. A central manda **só o nome do projeto, a referência da imagem auxiliar
e o token da prévia**: nunca um caminho. Protocolo **12**.

### 2. A pasta vem só da Engine

O agente lista os containers do projeto (label `com.docker.compose.project`)
e lê deles a pasta (`com.docker.compose.project.working_dir`), os arquivos
compose (`...config_files`) e os de ambiente (`...environment_file`). Pastas
diferentes entre containers, ou nenhuma, não têm prévia.

### 3. O que fica — regras genéricas, sem nome de projeto

- os arquivos compose e de ambiente (`.env` sempre);
- a origem de todo **bind mount** dos containers do projeto que está dentro
  da pasta (do `Mounts` da Engine);
- todo caminho que o próprio compose cita: string que começa com `./`
  (sintaxe curta de volume incluída), `env_file:`, `file:` (configs e
  secrets), `include:`, `path:` — **fora** do bloco `build:`, que é
  justamente o código.

Todo o resto da pasta sai. A listagem só abre a raiz e as pastas acima do que
fica; o que sai é sempre a entrada de mais alto nível (a pasta `apps` inteira,
não cada arquivo dela).

### 4. O que impede

- pasta na raiz, do sistema (`/etc`, `/usr`, `/var/lib/docker`...), uma casa
  (`/root`, `/home/<usuário>`) ou dentro de `AGENT_STACKS_DIR`; o projeto do
  deploy contínuo (`deploy_targets`, na central);
- container protegido (`com.netmonitor.protected`) ou o do próprio agente;
- **imagem compilada no servidor**: nome padrão do Compose para serviço com
  `build:`, ID cru no lugar do nome, ou o que a conferência de atualizações
  ([ADR 030](030-atualizacao-de-imagens.md)) já marcou `local_only` (central);
- serviço com `build:` que ainda vale depois de aplicar todos os arquivos na
  ordem do Compose (`build: !reset null` num arquivo de produção anula);
- arquivo compose ilegível, ausente ou fora da pasta;
- mais de 5 000 entradas a remover.

### 5. Prévia, nome digitado e token

A tela mostra a pasta, o que sai e o que fica (com o motivo e o tamanho), os
impedimentos e os avisos (o `.git` sai junto; pasta montada fica inteira). A
limpeza exige o **nome do projeto digitado** e o `token` da prévia: SHA-256 da
pasta e dos caminhos que ficam e saem (sem os tamanhos). O agente **refaz a
prévia** e só remove se o token for o mesmo — o que mudou no disco entre a
prévia e a confirmação pede prévia nova. **Sem cópia**: o código está no
repositório; guardar um tar no servidor anularia o objetivo.

### 6. Execução num auxiliar sem rede

O agente (em container ou nativo com `DynamicUser`) não toca o disco do host
diretamente. Cada passo roda num container efêmero da imagem
`netmonitor-rsync` (a do [ADR 026](026-mover-projeto-entre-servidores.md),
conferida pelo label `com.netmonitor.helper=rsync`), com `network_mode: none`,
sistema de arquivos só para leitura, `cap_drop: ALL` (+ só o necessário para
ler/apagar), `no-new-privileges`, log `none`, e **só a pasta do projeto**
montada em `/project` (bind não recursivo; só leitura na prévia). Três
scripts fixos — listar, ler os compose, remover — com os caminhos como
argumentos, nunca interpolados no texto.

A imagem chega ao host pelo mesmo `ImageImport` da migração, que segue sob
`deploy`: um host que ainda não a tem precisa de `deploy` na primeira
limpeza. Não se abriu exceção na permissão do `ImageImport`: carregar uma
imagem que o auxiliar executa como root é mais do que "apagar arquivos da
pasta".

## Consequências

- Projetos que só recebem imagens prontas ficam com a pasta mínima (compose,
  `.env`, arquivos montados), e o servidor sem o código.
- Um `git pull` naquela pasta deixa de funcionar — quem atualiza passa a ser
  o `docker compose pull` (ou a atualização de imagens do ADR 030). O aviso
  aparece na prévia.
- A regra de "o que o projeto usa" é heurística conservadora: na dúvida,
  fica. Caminho citado por variável (`${DIR}/x`) não é resolvido — por isso
  o compose com `build:` vivo impede, e a prévia é obrigatória.

## Adendo (2026-12-22) — Os scripts chamam o BusyBox

A imagem auxiliar só tem o `busybox`, sem os atalhos dos comandos. Os scripts
chamavam `rm`, `du`, `cut` e `head` direto e a remoção não apagava nada; agora
usam `busybox <comando>`.

## Adendo (2026-12-23) — A limpeza roda em segundo plano

`POST .../prune` confere o que dá para recusar na hora (nome digitado, forma do
token, `cleanup`, impedimentos do banco) e volta com `202`. O resto — entregar a
imagem auxiliar, a prévia refeita no agente e a remoção — segue em segundo
plano (`project_prune/jobs.rs`). O andamento e o resultado vão pelo SSE no
snapshot `docker:project-prune`, um por projeto: a tela pode ser fechada e
reaberta. O último resultado fica 24 h.

- **Uma por projeto**, em qualquer processo da central (`409` na segunda): uma
  trava consultiva do PostgreSQL por projeto (`Coordination::exclusive`) e, no
  agente, a mesma vez do deploy (`docker/project_turn.rs`), que só é solta quando
  o auxiliar acaba — mesmo que a central tenha desistido.
- **Sem dono, não fica "em andamento":** quem acompanha dá sinal a cada 10 s; sem
  ele por 2 min, a limpeza deixa de travar o projeto e a tela pede outra prévia.
- **Nunca junto com um deploy ou uma migração do mesmo projeto.** Projeto do
  deploy contínuo ou preso a uma migração é recusado, no pedido e de novo antes
  de remover; a migração recusa a origem ou o destino em limpeza, na conferência
  e ao executar; o despachante deixa o deploy na fila até a limpeza acabar.
- **Central reiniciada no meio:** o agente termina o que recebeu, mas o
  andamento se perde — não há tabela para isto. A tela diz que não sabe como
  terminou e pede uma prévia, que mostra o que sobrou. O pedido já está na
  auditoria.
- `DockerCall::ProjectActivity` (protocolo 13, só leitura) deixa a central ver uma
  limpeza que o agente ainda executa sem ela.
