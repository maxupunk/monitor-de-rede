# ADR 030 — Atualização de imagens nos servidores Docker

## Status

**Aceito** (2026-12-05). Estende o [ADR 011](011-agente-remoto.md) (agente remoto só de saída e política local soberana), o [ADR 014](014-docker-local-pelo-agente.md) (Docker de todo host pelo agente), o [ADR 021](021-deploy-continuo-pelo-agente.md) (OIDC, janelas, aprovação e `deploys::access`), o [ADR 022](022-registry-proprio.md) (registry próprio `/v2`), o [ADR 025](025-varios-processos-lider-e-notify.md) (rotinas só no líder + `NOTIFY`) e o [ADR 028](028-hexagonal-onde-sim-onde-nao.md) (estado de processo no `shared_store`, decisão pura com `now`). Empilha-se sobre o [ADR 029](029-runners-github-pelo-agente.md) (`PROTOCOL_VERSION` 10 → **11**, migration `m20261207_000001_image_updates`, `tables.rs` 73 → **76**).

Decisões de produto aprovadas para a v1:

1. **Modo padrão sem política explícita**: `notify` (mostra selos e envia resumo por host/ciclo, uma vez por digest).
2. **Notificações**: resumo por host e por ciclo para digests inéditos; falha, rollback e aprovação pendente sempre notificam; sucesso de automático é opcional (`notifyAutoSuccess`, desligado por padrão).
3. **Gatilhos de CI**: hook OIDC em `/api/deploy-hooks/github/images` + push no registry próprio (`/v2`) na v1; evento `registry_package` do GitHub App fica para a v1.1.
4. **Regras de alerta**: não gera incidente em `/alerts` na v1 (é notificação, não falha).
5. **Reverter após o fato**: oferecido quando a imagem anterior ainda está no host (com aviso de que `docker image prune` a remove).
6. **Registry alcançável apenas da LAN do host remoto**: reportado como `unreachable` na v1.
7. **Cadência e orçamento**: verificação padrão a cada **6 h** (configurável de 1 a 168 h) e teto de **100** consultas novas ao Docker Hub por ciclo.
8. **Mecanismo de atualização**: recreate pela Engine API (`docker/update.rs`), preservando funcionamento para containers fora de `AGENT_STACKS_DIR`; projetos gerenciados pelo deploy contínuo seguem em Deploys.
9. **Assistente IA**: ferramenta `image_update_action` fica para a v2.

## Contexto

O NetMonitor já atualiza **um** container manualmente no agente (`DockerCall::UpdateContainer`, permissão `update`, `docker/update.rs` com pull, recreate preservando configuração/volumes/redes, espera de healthcheck por 90 s e rollback automático). Contudo:

- o pull era anônimo (`create_image(..., None, None)`), falhando em registries privados;
- não havia verificação se a tag em uso possui digest mais novo no registry;
- faltavam atualização em lote (projeto/servidor), histórico auditável, políticas de automação, gatilho vindo do GitHub CI e reversão manual posterior.

Reaproveitar o modelo de `deploy_targets` ([ADR 021](021-deploy-continuo-pelo-agente.md)) foi descartado porque alvos de deploy exigem repositório Git, arquivos compose em `AGENT_STACKS_DIR`, `.env` versionado e tag imutável por commit — enquanto containers comuns (compose externo, `docker run`, imagens de terceiros como `nginx:alpine`) usam tags móveis e não possuem repositório de stack.

## Decisão

### 1. Verificação de digest na central (HEAD + cache + governador)

Quem consulta os registries para saber se há imagem nova é a **central**, num verificador compartilhado no líder (`spawn_while_leader(LeaderRole::Background, "verificador_de_imagens", ...)`):

- O agente **não ganha permissão nem operação nova** para verificar: a central usa apenas `read` (`ListContainers` + `ListImages`) e compara os `RepoDigests` locais com o digest remoto da tag.
- **Credenciais não saem da central** em consultas de verificação; um único `HEAD /v2/<repo>/manifests/<tag>` (lendo `Docker-Content-Digest` do index multi-arquitetura) atende todos os hosts que usam a mesma imagem.
- O `governor` (objeto `Clone` + `Arc` no `shared_store`, [ADR 028](028-hexagonal-onde-sim-onde-nao.md)) aplica semáforo por registry (2) e global (8), respeita `Retry-After` em 429, mantém cache com TTL de 90% do intervalo e limita consultas novas ao Docker Hub (orçamento padrão 100/ciclo; `HEAD` não consome cota de pull, e fallback `GET` nunca é usado no Docker Hub).
- **Imagem compilada no servidor** (emenda de 2026-12-07): com o image store do containerd (padrão da Engine 29), até a imagem compilada no host ganha `RepoDigests`, então eles não provam mais que ela veio de um registry. A classificação (`classify::built_here`, pura) marca `local_only` sem consultar a rede quando o nome é o que o Compose dá a um serviço com `build:` (`<projeto>-<serviço>`, sem registry nem dono) ou quando a conferência anterior já concluiu isso para a mesma referência e o mesmo ID local; e marca `local_only` quando o **espaço oficial do Docker Hub** (`library/*`, onde cai todo nome sem registry nem dono) recusa a consulta — toda imagem oficial é pública, então a recusa quer dizer "nunca publicada", não "falta credencial". Fora desse espaço a recusa continua `unauthorized`, com a mensagem separando "a imagem só é entregue com login" (nenhuma credencial enviada) de "a credencial cadastrada não foi aceita". O ID abreviado que a Engine mostra no lugar do nome (`3488b4df2f03`) não é mais lido como `docker.io/library/3488b4df2f03`.
- Imagens do **registry próprio** (`settings.internalRegistryHosts`) são resolvidas diretamente pelo banco (`servers_registry::catalog::resolve`), sem HTTP nem orçamento.
- Apenas `https://` é permitido (salvo `insecureRegistries` explícito); desafios `Bearer` exigem `realm` em `https://`, timeout de 10 s e sem repasse de credencial em redirects entre hosts.

### 2. Protocolo 11 e autenticação somente no pull (`X-Registry-Auth`)

`PROTOCOL_VERSION` sobe de 10 para **11** (handshake estrito) com `backend/crates/agent-protocol/src/docker/updates.rs`:

- `DockerCall::PullImage { image, registry: Option<RegistryAuth> }` e `DockerCall::UpdateContainer { request: ContainerUpdateRequest }` continuam sob `Permission::Update` (fora do padrão em agentes remotos).
- `ContainerUpdateRequest` acrescenta `registry: Option<RegistryAuth>` (`Secret` no fio) e `revert_to: Option<String>` (`sha256:<64 hex>` de uma imagem já presente no host, reetiquetada e recriada sem pull).
- `UpdateContainer` passa a devolver `ContainerUpdateOutcome` (`name`, `image`, `changed`, `previous_image_id`, `image_id`, `repo_digests`, `message`).
- A credencial é escolhida **exclusivamente** em `deploys::access::registry_auth_for`, validada nos dois lados com `registry_matches(image, cred.registry)` e entregue à Docker Engine apenas pelo cabeçalho `X-Registry-Auth` — nunca gravada em disco, linha de comando, banco, log ou SSE.

### 3. Políticas, label soberana e exclusões

Três tabelas em nova migration (`m20261207_000001_image_updates`, compatível com PostgreSQL e SQLite): `image_update_policies`, `image_update_checks` e `image_update_runs` (total de **76** tabelas em `tables.rs`), além das configurações globais em `system_settings` (chave `image_updates`).

- **Modos**: `off`, `notify`, `auto_ci` e `auto`, com precedência `host` < `project` < `container`.
- **Label soberana no container**: `com.netmonitor.update=disabled` exclui o container; `com.netmonitor.update=notify` bloqueia automação. A central nunca amplia o que a label restringe.
- **Sempre fora de atualização automática/manual por aqui**: containers `com.netmonitor.protected`, o próprio container da central, projetos que já são alvo de deploy contínuo (`managed_by_deploy`), referências fixadas por digest (`pinned`) e imagens apenas locais (`local_only`).
- **Lotes e execução**: cada atualização vira linha em `image_update_runs` com reivindicação atômica em `begin_write`. Lotes (projeto ou servidor) respeitam `com.docker.compose.depends_on` (fallback alfabético) e interrompem os itens restantes na primeira falha. O despachante (`despachante_de_imagens`) roda no líder respeitando janela de manutenção (`deploys/window.rs`) e aprovação (`requires_approval`).

### 4. Gatilhos automáticos: OIDC do GitHub CI e registry próprio

- **GitHub Actions (v1)**: nova rota `POST /api/deploy-hooks/github/images` no mesmo conjunto de hooks OIDC do [ADR 021](021-deploy-continuo-pelo-agente.md) (`oidc::verify`, `audience = netmonitor-deploy`, `jti` de uso único, somente eventos `push` e `workflow_dispatch` — PR nunca dispara). O corpo traz até 20 itens `{ image, digest? }`. O token **não escolhe host nem container**: só casa com políticas `auto_ci` que autorizam aquele repositório e `githubRef`. Antes de puxar, o despachante confere por `HEAD` sem cache que o registry já publica o `digest` informado.
- **Registry próprio (v1)**: quando `catalog::set_tag` atualiza uma tag em `/v2`, a central aciona `image_updates::auto::internal_tag_moved` para políticas `auto` e `auto_ci` sem repositório GitHub fixado.

### 5. Tempo real exclusivamente por SSE (`docker:updates`)

- Novo tópico SSE `docker:updates` (snapshot `docker-updates:{host_key}` contendo `ImageUpdatesHostView` e `activeRuns`), reaproveitando o prefixo `docker:` já autorizado em `ServersPolicy`.
- As linhas de progresso ao vivo continuam em `docker:operation` (correlacionadas por `operationId`).
- A tela faz apenas um `GET /api/docker/updates` inicial e aplica todas as atualizações em memória via SSE, sem polling.

## Alternativas descartadas

- **Transformar em "modo imagem" de `deploy_targets`**: acoplaria containers avulsos e tags móveis a colunas de Git/compose/`.env` em `AGENT_STACKS_DIR`, violando SRP/ISP e criando dois donos para o mesmo container.
- **Consultar registries direto nos agentes**: obrigaria a distribuir credenciais de registry para cada servidor remoto, multiplicaria chamadas `HEAD` para a mesma imagem e fragmentaria o controle de rate limit.
- **Usar `docker compose pull && up -d` no agente**: não funciona para containers avulsos nem para projetos compose fora de `AGENT_STACKS_DIR`, que o agente em container não enxerga.
- **Segredo estático na URL ou HMAC compartilhado no hook do CI**: rejeitado pelos mesmos motivos de segurança do [ADR 021](021-deploy-continuo-pelo-agente.md) (sem expiração curta nem identidade criptográfica do repositório/ref).
- **Abrir incidente em `/alerts` para toda versão disponível**: misturaria atualização de rotina com falha operacional.

## Consequências

### Positivas

- Visibilidade centralizada de imagens pendentes em todos os servidores Docker (aba **Atualizações**, selos em Containers, Compose, Visão Geral e Servidores Remotos), sem polling no navegador.
- Atualização unitária ou em lote com ordem por dependência, parada na primeira falha, healthcheck de 90 s, rollback automático e reversão posterior.
- Suporte a registries privados (Docker Hub, GHCR, privados e registry próprio) mantendo credenciais centralizadas e fora do disco dos agentes.
- Automação segura a partir do GitHub Actions via OIDC sem segredos estáticos no repositório.

### Custos e trabalho extra

- Incremento do protocolo para v11 (`PROTOCOL_VERSION = 11`), exigindo atualização dos agentes.
- Nova migration (`m20261207_000001_image_updates`) elevando o banco principal para 76 tabelas.
- Registries internos alcançáveis apenas pela LAN de um agente remoto aparecem como `unreachable` na v1.
- A reversão posterior depende da imagem anterior não ter sido removida por `docker image prune`.

## Adendo (2026-12-22) — Recriar sem perder nem prender nada

- **O container novo não herda a imagem antiga.** O `CMD`, o `ENV`, as labels e
  o healthcheck que vieram da imagem ficam de fora do recreate
  (`docker/image_defaults.rs`); vai só o que o operador pediu.
- **Volume anônimo continua o mesmo**, inclusive o declarado sem origem.
- **"De pé" exige dez segundos sem cair** quando não há healthcheck
  (`docker/stability.rs`).
- **A volta é conferida.** O agente relê o container original depois do
  rollback e diz se ele voltou; sem essa prova, a tela não afirma que voltou.
- **Recusas:** container com `--rm` e container que empresta a rede a outros
  (`network_mode: service:x`), que deve ser atualizado pelo projeto.
- **Label e `depends_on` gravados na verificação** (`m20261222_000003`), em vez
  de só na memória. A label é relida no container antes de uma atualização
  automática.
- **Orçamento do Docker Hub por ciclo**, somando os servidores; cada ciclo
  começa por um servidor diferente.
- **Sinal de vida.** Só a execução sem sinal há 3 min é dada como interrompida.

## Evoluções previstas (v1.1 / v2)

- **v1.1 — Webhook `registry_package` do GitHub App**: disparar atualizações `auto_ci` via assinatura HMAC (`packages: read` no app), dispensando o job OIDC no workflow.
- **v2 — Verificação pela LAN do agente**: `DockerCall::RegistryDigest` fechado sob `update` para registries acessíveis apenas da rede interna do host remoto.
- **v2 — Ferramenta de IA (`image_update_action`)**: sempre confirmada a cada chamada, seguindo o padrão de `deploy_action`.
- **v2 — Fato opcional para regras de alerta**: caso operadores desejem escalar imagens obsoletas em `/alerts`.
