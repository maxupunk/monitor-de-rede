# Instalação com Docker

O NetMonitor é distribuído como **imagens prontas** no GitHub Container
Registry. Não é preciso clonar o repositório nem compilar nada: um arquivo
`docker-compose.yml` descreve a instalação, e atualizar é baixar as imagens
novas.

| Imagem | O que é |
| :--- | :--- |
| `ghcr.io/maxupunk/netmonitor` | A central: API, interface web, scheduler, Syslog e WireGuard (amd64 e arm64) |
| `ghcr.io/maxupunk/netmonitor-agent` | O agente: Docker deste host e de servidores remotos (amd64 e arm64) |

## Requisitos

- Docker Engine 24 ou mais novo, com o plugin **Docker Compose v2**
  (`docker compose version`) — inclusive o do Container Manager do Synology.
  A [rede do host](#rede-do-host) pede o Compose **2.24.4+**.
- 2 GB de RAM livres para a central e o banco. A IA local (Ollama/Ollaya) é
  opcional e só ocupa memória quando um modelo é baixado e usado.

## Instalar

```bash
mkdir netmonitor && cd netmonitor
curl -fsSLO https://github.com/maxupunk/monitor-de-rede/releases/latest/download/docker-compose.yml
docker compose up -d
```

No Windows (PowerShell), troque o `curl` por
`curl.exe -fsSLO https://github.com/maxupunk/monitor-de-rede/releases/latest/download/docker-compose.yml`.

Pronto: a interface abre em <http://IP-DO-SERVIDOR:3333>. Não há `.env` a
preencher — a senha do banco, o `JWT_SECRET` e a `ENCRYPTION_KEY` são sorteados
no primeiro boot e ficam no volume `netmonitor-secrets`.

### Primeiro acesso

Banco novo não tem usuário: o endereço leva a `/setup`, que pede nome, e-mail,
senha e o **token de instalação**. Ele sai no log do primeiro boot:

```bash
docker compose logs netmonitor | grep setup_token
# se a linha já saiu do log:
docker compose exec netmonitor backend-cli task auth_setup_token
```

Concluído o cadastro, o token deixa de valer e novos usuários são criados pela
própria interface.

### Guarde a chave de cifra

```bash
docker compose run --rm netmonitor-init show
```

Guarde a `encryption_key` junto do backup do banco. Ela cifra as senhas de
equipamentos, as chaves da VPN, os destinos de backup, a chave do GitHub App, as
chaves de API da IA e o `.env` dos deploys: um banco restaurado sem ela fica com esses dados
ilegíveis. `docker compose down -v` apaga **os volumes** — banco, segredos e
stacks juntos; `docker compose down` sozinho não apaga nada.

## Atualizar

```bash
docker compose pull
docker compose up -d
docker image prune -f   # opcional: remove as imagens antigas
```

O `up -d` recria só os containers cuja imagem mudou; as migrations do banco
rodam sozinhas no boot da central. Os volumes continuam intactos.

**Agentes remotos se atualizam sozinhos** ([ADR 031](adr/031-autoatualizacao-do-agente.md)):
ao ser recusado por versão, o agente baixa o binário da própria central e se
reinicia nele. Não é preciso visitar cada servidor.

### Instalação antiga, compilada no servidor

Quem instalou com `docker compose up -d --build` a partir do repositório passa
para as imagens na mesma pasta — o nome da pasta é o nome do projeto, e é ele
que liga os containers aos volumes:

```bash
cd monitor-de-rede        # a pasta onde a instalação foi feita
git pull                  # traz o compose novo, só de imagens
docker compose pull
docker compose up -d --remove-orphans
docker image rm netmonitor:latest netmonitor-agent:latest   # as imagens compiladas
```

Banco, segredos, configurações e o `.env` continuam valendo. `CARGO_BUILD_JOBS`
deixa de ter efeito: não há mais compilação.

### Versões

Cada release publica as duas imagens com as mesmas tags:

| Tag | Acompanha |
| :--- | :--- |
| `latest` | a release mais recente (padrão) |
| `1` | as releases 1.x |
| `1.0` | as correções da 1.0 |
| `1.0.5` | exatamente essa versão (não muda nunca) |

A central e o agente local usam **a mesma** `NETMONITOR_VERSION`, então nunca
ficam em versões diferentes. Para fixar uma versão, crie o `.env` com:

```dotenv
NETMONITOR_VERSION=1.0.5
```

e, para atualizar, troque o número e rode `docker compose pull && docker compose up -d`.
Voltar a uma versão anterior não desfaz as migrations que a nova aplicou: para
isso, restaure o backup do banco feito antes da atualização.

O próprio `docker-compose.yml` raramente muda. Para levar também os ajustes
dele, baixe-o de novo com o mesmo `curl` antes do `pull` — o da release mais
recente sempre combina com as imagens dela, e o `.env` e o
`docker-compose.override.yml` ficam como estão.

## Personalizar

Nunca edite o `docker-compose.yml`: ele é substituído quando você baixa uma
versão nova. Há dois lugares para os seus ajustes, e o Compose lê os dois
sozinho.

### `.env` — portas, fuso, versão

Baixe o modelo comentado e descomente só o que quiser mudar:

```bash
curl -fsSL -o .env https://github.com/maxupunk/monitor-de-rede/releases/latest/download/env.example
```

| Variável | Padrão | Para quê |
| :--- | :--- | :--- |
| `NETMONITOR_VERSION` | `latest` | versão das imagens (ver acima) |
| `TZ` | `America/Fortaleza` | fuso dos containers |
| `APP_EXTERNAL_PORT` | `3333` | porta da interface no host |
| `APP_PORT` | `3333` | porta de escuta dentro do container (no modo host, a do host) |
| `SYSLOG_EXTERNAL_PORT` | `514` | porta que os equipamentos usam para o Syslog |
| `SYSLOG_LISTEN_PORT` | `5514` | porta de escuta do Syslog (sem privilégio, `>= 1024`) |
| `WG_EXTERNAL_PORT` / `WG_LISTEN_PORT` | `51820` | porta UDP do WireGuard publicada / escutada |
| `LOCAL_AGENT_ALLOW` | `read,lifecycle,update,compose,volume_export,monitor,deploy,build,migrate` | o que o agente local pode fazer no Docker deste host |
| `SETUP_TOKEN` | sorteado | token do primeiro acesso, para provisionamento automatizado |
| `LOG_LEVEL` | `info` | `trace`, `debug`, `info`, `warn` ou `error` |
| `SCHEDULER_INTERVAL_SECONDS` | `5` | ritmo do ciclo de monitores |
| `SYSLOG_ENABLED` | `true` | liga o servidor de Syslog |
| `SYSLOG_NAT_GATEWAYS` | — | gateways de NAT extras (ver [Syslog atrás de NAT](#syslog-atrás-de-nat)) |
| `SYSLOG_ACCEPT_UNKNOWN_SOURCES` | `false` | grava log de IP que não é de dispositivo nem rede cadastrada |
| `RETENTION_LOGS_DAYS` / `RETENTION_LOGS_MAX_MB` | `7` / `4096` | retenção dos logs: o que vencer primeiro |
| `BTEST_LISTEN` | `0.0.0.0:2000` | servidor do teste de enlace MikroTik; vazio desliga |
| `DB_MAX_CONNECTIONS` | `10` | conexões do pool (`DB_MIN_CONNECTIONS`, `DB_CONNECT_TIMEOUT`, `DB_IDLE_TIMEOUT` em ms) |
| `DOCKER_ENABLED` | `true` | `false` desliga o acesso do agente local à Engine |
| `AGENT_RUNNER_IMAGES` | — | imagens aceitas nos runners do GitHub ([ADR 029](adr/029-runners-github-pelo-agente.md)), com `runner` no `LOCAL_AGENT_ALLOW`. Limites de quantidade, CPU e memória ficam na tela (**Runners do GitHub → Limites por servidor**); `AGENT_RUNNER_MAX`, `AGENT_RUNNER_CPUS` e `AGENT_RUNNER_MEMORY` seguem como teto rígido opcional e avançado no ambiente do agente (sem eles vale o configurado na central) |
| `OLLAYA_API_KEY` | — | exige `Authorization: Bearer` no Ollaya; a central recebe o mesmo valor |
| `OLLAYA_KEEP_ALIVE` / `OLLAMA_KEEP_ALIVE` | `30m` | quanto tempo um modelo da IA fica carregado sem uso |
| `OLLAMA_CONTEXT_LENGTH` | `16384` | janela de contexto do chat (o `/v1` ignora o `num_ctx` da tela) |
| `AI_WEB_SEARCH` / `AI_WEB_SEARCH_URL` | — | `off` desliga a pesquisa web da IA; a URL troca o DuckDuckGo por um SearXNG próprio |
| `DECIDER_MODELS_URL` / `CHAT_MODELS_URL` | releases do GitHub | origem dos pesos dos modelos baixados pela tela |
| `FRONTEND_ORIGIN` | `http://localhost:3333` | CORS; só importa a quem serve a interface de outro endereço |
| `POSTGRES_PASSWORD`, `JWT_SECRET`, `ENCRYPTION_KEY` | sorteados | só para migrar de outra instalação (ver [Segredos](#segredos)) |

### `docker-compose.override.yml` — todo o resto

Qualquer outra coisa — uma variável da central que não está na tabela, uma
pasta a mais para o agente, GPU para a IA — vai num `docker-compose.override.yml`
na mesma pasta. Ele é mesclado por cima do principal a cada comando e não é
tocado pelas atualizações. Exemplo:

```yaml
services:
  netmonitor:
    environment:
      RETENTION_METRICS_DAYS: 60     # métricas por 60 dias
      WG_ENABLED: "false"            # sem VPN
  netmonitor-agent:
    volumes:
      - /srv:/srv:ro                 # projetos compose deste host, no mesmo caminho
  ollama:
    gpus: all                        # GPU NVIDIA para o chat da IA
```

Outras variáveis úteis da central: `RETENTION_MONITOR_RESULTS_DAYS` (14),
`RETENTION_METRICS_DAYS` (30), `RETENTION_DISCOVERY_DAYS` (7),
`RETENTION_ALERT_EVENTS_DAYS` (90), `RETENTION_NOTIFICATIONS_DAYS` (30),
`RETENTION_AUDIT_DAYS` (365), `RETENTION_PLUGIN_RUNS_DAYS` (90),
`TRUSTED_PROXIES` (ver [Atrás de um proxy reverso](#atrás-de-um-proxy-reverso-ou-túnel)),
`WG_ENABLED`, `AGENT_SERVER_URL` (endereço que os agentes remotos usam para
chegar à central), `AGENT_IMAGE`, `TELEMETRY_ENABLED`, `OUI_AUTO_UPDATE`,
`OUI_SOURCES`, `PORT_SCAN_MAX_CONCURRENCY` e `SNMP_DISCOVERY_TIMEOUT_MS`.
Credenciais SNMP e canais de notificação não vêm do ambiente: são cadastrados
na interface. Também é lá (**Configurações → Sistema**) que se ajusta por quanto
tempo guardar o histórico por hora dos monitores e os padrões de log que
pararam de aparecer (120 dias cada; o que passa do prazo é apagado em
definitivo).

Confira o resultado da mescla com `docker compose config`.

## Rede do host

O padrão usa a bridge do Docker e publica as portas. O modo host tira essa
tradução: API, interface, Syslog e WireGuard usam direto a rede da máquina. É o
recomendado em servidor Linux, porque o Syslog chega com o IP real do
equipamento e a descoberta enxerga a camada 2 (MAC).

1. Baixe o override ao lado do compose:

   ```bash
   curl -fsSLO https://github.com/maxupunk/monitor-de-rede/releases/latest/download/docker-compose.host.yml
   ```

2. Ative-o no `.env` e escolha portas livres no host:

   ```dotenv
   COMPOSE_PATH_SEPARATOR=:
   COMPOSE_FILE=docker-compose.yml:docker-compose.host.yml
   APP_PORT=3334
   SYSLOG_LISTEN_PORT=5514
   ```

   - `APP_PORT` é a porta real da interface; `APP_EXTERNAL_PORT` não é usada.
   - `SYSLOG_LISTEN_PORT` é a porta escutada **e** a que os equipamentos usam
     (`>= 1024`, a central roda sem capabilities); `SYSLOG_EXTERNAL_PORT` não é
     usada.
   - A porta da VPN (**VPN → Servidor → Porta UDP**, ou `WG_LISTEN_PORT`) e a
     do teste de enlace (TCP 2000) também precisam estar livres.
   - O PostgreSQL, o Ollaya e o Ollama passam a escutar só no loopback do host,
     nas portas `POSTGRES_HOST_PORT` (15432), `OLLAYA_HOST_PORT` (11435) e
     `OLLAMA_HOST_PORT` (11434).

3. Aplique e confira:

   ```bash
   docker compose up -d
   curl -fsS http://localhost:3334/_health   # {"ok":true}
   ```

Libere no firewall só o necessário: TCP `APP_PORT` (interface), UDP/TCP
`SYSLOG_LISTEN_PORT`, a UDP do WireGuard e a TCP 2000 do teste de enlace. O
volume de dados é o mesmo nos dois modos — trocar de rede não apaga nada. Para
voltar à bridge, comente o `COMPOSE_FILE` e rode `docker compose up -d`.

No modo host o serviço `icmp-sysctl` grava no host o
`net.ipv4.ping_group_range`, sem o qual o ping sem privilégio da central
([ADR 003](adr/003-icmp-dgram.md)) falha com "Ping indisponível". Ele confere a
cada `ICMP_SYSCTL_INTERVAL` segundos (300) e só amplia a faixa. Prefere cuidar
disso no host? Persista o sysctl em `/etc/sysctl.d/` e o guardião só observa.

> **NAS / Synology DSM (kernel sem o módulo `wireguard`):** o container usa
> sozinho o `wireguard-go` via `/dev/net/tun`. Se o DSM reiniciar sem carregar
> o driver TUN, agende em **Painel de Controle → Agendador de Tarefas** uma
> tarefa na inicialização, como `root`, executando `insmod /lib/modules/tun.ko`.

### Syslog atrás de NAT

A publicação de portas da bridge reescreve o IP de origem — no Docker Desktop
(Windows e macOS) sempre, e no Linux quando o `userland-proxy` está no caminho:
o pacote chega vindo do gateway da bridge, não do roteador. A central detecta
isso, passa a identificar o equipamento pelo `HOSTNAME` que ele envia e avisa na
tela; isso depende de cada aparelho mandar um nome distinto (RouterOS precisa de
`bsd-syslog=yes`). Para receber o endereço real, use a rede do host.
`SYSLOG_NAT_GATEWAYS` só precisa ser preenchida com uma sub-rede fora do pool
padrão do Docker ou um relay de Syslog na frente.

## Atrás de um proxy reverso ou túnel

Para publicar a interface com HTTPS (Nginx, Caddy, Traefik, `cloudflared`), o
proxy precisa repassar três coisas:

- **`X-Forwarded-For`**, com o IP de quem conectou: dele saem o limite de
  tentativas de login, a auditoria e a regra do registry de só aceitar token
  pessoal vindo da rede interna;
- **conexões longas**: o tempo real (`/api/events/stream`) fica aberto o tempo
  todo, com um sinal de vida a cada 25 s — o tempo limite de leitura do proxy
  precisa ser maior que isso;
- **WebSocket** e corpo sem limite de tamanho, para os agentes remotos, o
  registry e a restauração de backup.

No Nginx (o `map` vai no bloco `http`):

```nginx
map $http_upgrade $connection_upgrade { default upgrade; '' ''; }

location / {
    proxy_pass http://IP-DO-SERVIDOR:3333;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $connection_upgrade;
    proxy_read_timeout 1h;
    client_max_body_size 0;
}
```

A central só acredita no `X-Forwarded-For` entregue por um proxy confiável — por
padrão, qualquer endereço de rede privada. Restrinja ao seu com
`TRUSTED_PROXIES` no override (`TRUSTED_PROXIES: "192.168.0.10"`; aceita uma
lista de IPs e faixas), ou use `none` se não há proxy na frente: vale então só o
endereço da conexão.

## Os serviços

| Serviço | Papel |
| :--- | :--- |
| `netmonitor-init` | grava os segredos no volume e sai; roda antes de todos |
| `netmonitor` | a central. Roda como usuário sem privilégio e sem capability; o `NET_ADMIN` fica só com o watcher do WireGuard, um processo à parte. Sistema de arquivos somente leitura |
| `postgres` | PostgreSQL 18 com o banco do sistema e o `netmonitor_logs` (Syslog), sem porta publicada ([ADR 020](adr/020-postgresql-padrao-do-container.md)) |
| `netmonitor-agent` | o único que monta o `docker.sock` ([ADR 014](adr/014-docker-local-pelo-agente.md)). Só faz o que `LOCAL_AGENT_ALLOW` permite — a central não amplia a lista |
| `ollaya` | modelos de decisão da IA, baixados sob demanda em **Configurações → IA → Decisor** |
| `ollama` | o LLM do chat da IA local, baixado sob demanda em **Configurações → IA → Ollama**. GPU NVIDIA: `gpus: all` no override |

Para não subir um serviço opcional (`netmonitor-agent`, `ollaya` ou `ollama`),
ponha-o num perfil que nunca é ativado, pelo override:

```yaml
services:
  ollama:
    profiles: ["desligado"]
```

e rode `docker compose up -d --remove-orphans`. Os volumes dele ficam guardados.

A central e o agente levam a label `com.netmonitor.protected=true`: a interface
não os para, remove nem recria — derrubaria a própria tela. Por isso a
atualização do NetMonitor é feita no host, pelo `docker compose pull`.

### Atualizar agentes pela central

Depois de atualizar a central, agentes conectados com versão diferente aparecem
em **Servidores → Servidores remotos** (`/remote-servers`) com o selo
**Atualização disponível** ([ADR 033](adr/033-atualizacao-do-agente-sob-demanda.md)):

- **Individual:** clique em **Atualizar agente** no card (ou no menu do card).
- **Em lote:** clique em **Atualizar todos (N)** no topo. A central atualiza
  **um servidor por vez** (remotos primeiro, agente local por último) e só passa
  para o próximo quando o anterior reconecta na versão nova; qualquer falha ou
  timeout interrompe o restante automaticamente.
- O agente baixa o binário da própria central, confere tamanho e SHA-256, nunca
  rebaixa e respeita `AGENT_AUTO_UPDATE=false`. Agentes instalados antes do
  ADR 033 precisam de **uma última reinstalação** pelo **Código de instalação**
  para passar a aceitar o comando sob demanda.

Dentro do container, `127.0.0.1` é o próprio container. Para fazer backup de um
banco ou NAS que roda nesta máquina, cadastre-o como `host.docker.internal`.

Para gravar backups num disco externo, monte-o dentro da raiz dos
armazenamentos locais pelo override (`- /mnt/nas:/data/storage/nas` no serviço
`netmonitor`) e cadastre a subpasta `nas`. A central acerta o dono só da pasta
de montagem: numa subpasta que já exista no disco, libere a escrita para o
usuário dela (`chown -R 1000:1000 /mnt/nas/backups`).

O backup de um banco é montado por inteiro em `/data`, o volume
`netmonitor-data`, antes de ir ao destino: reserve ali espaço para a maior cópia
compactada. O arquivo temporário é apagado ao fim.

### Segredos

O `netmonitor-init` grava cada segredo em arquivo no volume
`netmonitor-secrets`: o do `.env`, se definido; senão o que já existe; senão um
sorteado. A central os lê por arquivo, então nada sensível fica no ambiente nem
no `docker inspect`. Mude depois do primeiro boot só sabendo o efeito: a
`ENCRYPTION_KEY` nova não lê o que a antiga cifrou, e a `POSTGRES_PASSWORD` nova
não troca a do banco — mude as duas (`ALTER USER netmonitor PASSWORD '...'`).

Trocou por engano? O valor substituído fica no volume e aparece no `show` como
`<nome>.anterior-<data>`: ponha-o de volta no `.env` e rode
`docker compose up -d`. A central confere a chave a cada boot e, se ela não abre
os segredos já gravados, diz quais no log (`docker compose logs netmonitor`).

Formato: `POSTGRES_PASSWORD` só letras e números (`openssl rand -hex 24`);
`JWT_SECRET` em base64 (`openssl rand -base64 64 | tr -d '\n'`);
`ENCRYPTION_KEY` com 32+ bytes (`openssl rand -base64 32`).

### A central reinicia com `password authentication failed`

A senha do volume `netmonitor-secrets` não é a do banco: o volume foi recriado ou
o `POSTGRES_PASSWORD` mudou. Ponha no banco a senha que o `show` mostra em
`postgres_password`:

```bash
docker compose exec postgres psql -U netmonitor -c "ALTER USER netmonitor PASSWORD 'a-senha-do-show'"
docker compose restart netmonitor
```

Se o volume foi recriado, a `encryption_key` também é outra: devolva a que você
guardou antes de cadastrar qualquer credencial.

### Diagnóstico do Docker deste host

Se a tela disser que o Docker deste servidor está indisponível:

```bash
docker compose ps netmonitor-agent
docker compose logs --tail=100 netmonitor-agent
docker compose exec netmonitor-agent ls -l /var/run/docker.sock
```

## Compilar a partir do código

Para desenvolver ou manter um fork, o `docker-compose.build.yml` do repositório
compila as imagens localmente (tag `:local`, que nunca se confunde com as
publicadas):

```bash
git clone https://github.com/maxupunk/monitor-de-rede.git && cd monitor-de-rede
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

A compilação Rust leva de 15 a 30 minutos e consome memória por processo: com
"cannot allocate memory", defina `CARGO_BUILD_JOBS=2` no `.env`.

As imagens oficiais são publicadas pelo workflow
[`docker-images.yml`](../.github/workflows/docker-images.yml) a cada release,
junto com o `docker-compose.yml`, o `docker-compose.host.yml` e o
`.env.example` (como `env.example`) como anexos da release.

## Desenvolvimento (sem Docker na central)

`docker compose -f docker-compose.dev.yml up -d` sobe só o PostgreSQL que o
`backend/config/development.yaml` espera (127.0.0.1:15432). A API roda com
`cargo run --bin backend-cli -- start` de dentro de `backend/`, e as variáveis
vêm do `.env` da raiz: `DATABASE_URL` e `SYSLOG_DB_URL` para outro Postgres,
`JWT_SECRET`/`ENCRYPTION_KEY` (ou `*_FILE`) e `WG_CONFIG_DIR=./tmp/wireguard`.
Fora dos testes o NetMonitor roda só em PostgreSQL.
