# NetMonitor

Monitoramento e gerenciamento de **redes** e de **servidores com Docker**, com
backend em **Rust (Loco.rs)** e frontend em **Flutter (Web PWA + Android, Material Design 3)**. A stack
inteira sobe de imagens publicadas, por `docker compose`: um container com API,
interface web, ciclo de monitores e servidor WireGuard, o **PostgreSQL 18** ao
lado e o agente local que atende o Docker do host.

## Principais recursos

| Área | Recursos e funções principais |
| :--- | :--- |
| **Dashboard** | Painel personalizável, widgets de disponibilidade, tráfego, latência, eventos, alertas e serviços SaaS, com atualização em tempo real. |
| **Inventário** | Organização por sites e redes, cadastro de dispositivos, identificação assistida de nome, sistema, fabricante, modelo e forma de acesso, interfaces e relacionamentos entre equipamentos. |
| **Descoberta de rede** | Varredura de CIDRs IPv4 e IPv6, descoberta por ICMP, TCP e SNMP, histórico e cancelamento de varreduras e conversão dos resultados em dispositivos monitorados. |
| **Monitoramento** | Checagens de ICMP, HTTP, TCP, DNS e SNMP, execução manual ou agendada, disponibilidade, latência, perda, métricas, histórico e consolidação horária. |
| **SNMP** | Teste de credenciais, coleta de interfaces e saúde, leitura de tráfego e estado operacional e criação assistida de monitores. |
| **Syslog** | Servidor UDP/TCP, ativação automática por acesso ao equipamento, identificação por hostname, associação isolada por dispositivo, filtros, acompanhamento em tempo real e retenção por idade e tamanho. |
| **Alertas** | Catálogo de regras, regras personalizadas, histerese, recuperação, detecção de instabilidade, correlação, análise de causa raiz, reconhecimento, silêncio e janelas de manutenção. |
| **Notificações** | Web Push, e-mail, Telegram, Discord e webhooks, respeitando silêncios, correlação e política de recuperação. |
| **Topologia** | Mapa de dispositivos e enlaces, vínculos automáticos ou manuais e nível de confiança da relação encontrada. |
| **VPN WireGuard** | Servidor e peers, geração de configurações e QR Code, rotação de chaves, dicas de firewall, telemetria do túnel e acesso a redes remotas. |
| **Sondas de rede** | Agentes autenticados para monitorar outros sites, fila persistente, heartbeat, buffer quando o servidor está indisponível e retomada automática. |
| **Ferramentas de rede** | Scanner de portas, consultas e benchmark DNS e diagnóstico complementar quando ICMP é filtrado. |
| **Docker** | Visão geral da Engine, containers e métricas, logs, volumes e exportação, redes, imagens e operações administrativas auditadas. |
| **Operação e segurança** | Usuários com perfis `admin`, `operator` e `viewer`, auditoria, backup e restauração das configurações, primeiro acesso protegido e segredos cifrados em repouso. |
| **Plataforma** | SPA instalável como PWA, eventos via SSE, PostgreSQL 18 no compose, SQLite só na suíte de testes e automonitoramento do próprio servidor. |

Para detalhes de componentes, fluxos e decisões técnicas, consulte
[`docs/arquitetura.md`](docs/arquitetura.md). O estado das entregas e dos itens
planejados está em [`docs/roadmap.md`](docs/roadmap.md). A frente atual — separar
Rede, Servidores e VPN em **áreas** que cada instalação liga conforme o uso — está
no [ADR 017](docs/adr/017-arquitetura-modular.md) e no
[roadmap da arquitetura modular](docs/roadmap_arquitetura_modular.md).

## Estrutura

| Diretório | O que é | Toolchain |
| :--- | :--- | :--- |
| `backend/` | API, scheduler, probe e migrations | `cargo` |
| `frontend/` | SPA Flutter Web (PWA) e app Android, servida pela própria API em produção | `flutter` / `dart` |
| `docker/` | Entrypoint e watcher do WireGuard | — |
| `docs/` | Arquitetura, roadmaps e ADRs | — |

O `package.json` da raiz existe **só** para atalhos do frontend. Não há comando
de backend em npm: o backend é `cargo`, rodado de dentro de `backend/`.

## Instalar

São só imagens prontas — nada a clonar nem a compilar. Num servidor com Docker
e o Compose v2:

```bash
mkdir netmonitor && cd netmonitor
curl -fsSLO https://github.com/maxupunk/monitor-de-rede/releases/latest/download/docker-compose.yml
docker compose up -d
```

Abra <http://IP-DO-SERVIDOR:3333>: o primeiro acesso pede o cadastro do
administrador e o **token de instalação**, que sai no log
(`docker compose logs netmonitor | grep setup_token`). Não há `.env` a
preencher — senhas e chaves são sorteadas no primeiro boot.

**Atualizar** é baixar as imagens novas; banco, configurações e históricos
ficam nos volumes, e as migrations rodam sozinhas:

```bash
docker compose pull && docker compose up -d
```

Os agentes dos servidores remotos se atualizam sozinhos ao reconectar.

> ⚠ **Guarde a `encryption_key`** (`docker compose run --rm netmonitor-init show`)
> junto do backup do banco: ela cifra as senhas de equipamentos, as chaves da
> VPN e os destinos de backup.

O [guia de instalação](docs/instalacao_docker.md) cobre o resto:

- fixar uma versão (`NETMONITOR_VERSION`);
- portas e fuso (`.env`);
- ajustes que sobrevivem às atualizações (`docker-compose.override.yml`);
- **rede do host**, que preserva o IP de origem do Syslog;
- o que o agente local pode fazer no Docker (`LOCAL_AGENT_ALLOW`);
- como compilar a partir do código.

## Backend — comandos (`cd backend`)

```powershell
cargo run --bin backend-cli -- start      # sobe a API
cargo run --bin backend-cli -- db migrate # aplica migrations
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Binários: `backend-cli` (a central) e `netmonitor-agent` (o agente remoto, sem
Loco nem banco — `cargo build --release --bin netmonitor-agent`).

Tarefas de CLI: `task auth_setup_token`, `task user:create`, `task probe_register`,
`task vpn_probe_register`, `task probe_run` (o agente do `vpn-probe` à parte),
`task scheduler_loop` (o ciclo em processo próprio, quando não se quer o
in-process) e `task scheduler_run` (um ciclo só, para depurar).

### Monitorar uma rede que a central não alcança

Use o **agente remoto** (abaixo) com `AGENT_ALLOW=read,monitor,discovery`: ele
executa os monitores e a descoberta a partir daquele site, só com o endereço da
central e o código da tela.

A tarefa `probe_run`, mais antiga, é a que sustenta o `vpn-probe` à parte
(`VPN_PROBE_EXTERNAL=true`). Ela sobe pelo mesmo `backend-cli` da central e por
isso só parte com `DATABASE_URL` e `JWT_SECRET` válidos no ambiente — não serve
para um site sem acesso ao banco.

### Agente remoto (Docker, host e monitores de outros servidores)

O agente leva a central para dentro de outros servidores: inventário e ações
Docker (ciclo de vida, pull/recriação com rollback, compose), métricas do host
e dos containers com histórico de 1 minuto por 30 dias e os monitores/descoberta
executados a partir daquele site. Ele **só disca para fora** — por WebSocket,
de preferência pelo túnel da VPN — e não abre porta nenhuma no servidor
([ADR 011](docs/adr/011-agente-remoto.md)).

Em Coleta remota → Servidores remotos → **Conectar servidor**, a tela pergunta
por onde o servidor alcança a central. Todo o tráfego do agente (comandos,
Docker, deploy, backup de banco) passa pelo caminho escolhido — ele não troca
de caminho sozinho.

1. **Pela VPN (mais seguro, para servidor em outra rede):** abre o assistente
   de peer já no perfil Linux. Um script só sobe o túnel WireGuard até o IP
   público da central e instala o agente com um código de uso único; ele nasce
   vinculado ao dispositivo do túnel e a credencial dele **só vale vinda do IP
   daquele peer**. É o mesmo resultado de VPN → Novo peer com "Conectar este
   servidor à central". O domínio da central não entra nesse caminho: serve
   quando ele só atende HTTPS por um proxy (Cloudflare Tunnel, por exemplo) e
   a VPN chega pelo IP público.
2. **Na mesma rede:** conexão direta pelo IP da rede local, sem VPN.
3. **Pela internet (HTTPS):** o agente disca para o domínio da central. Use só
   com HTTPS; a tela avisa quando o endereço escolhido é HTTP fora de rede
   privada.

Nos caminhos diretos a tela mostra o comando systemd
(`curl …/api/agents/install.sh | sudo … sh`) e o `docker run` com o endereço e
o código embutidos, e o seletor de "Endereços deste servidor" já vem no tipo
do caminho. Há também `docker/agent/docker-compose.yml`. Pelo túnel vale a
`APP_PORT`; pela rede local e pela internet, a `APP_EXTERNAL_PORT` publicada.

Um servidor já conectado por outro caminho passa para o túnel com **Mover para
a VPN**, no card dele: o peer novo recebe o mesmo cadastro (monitores e
histórico ficam) e, gerado o script, ele só reconecta pelo túnel.

A política é **local**: `AGENT_ALLOW` no servidor remoto define o que ele aceita.
Ao conectar, a tela mostra as permissões **todas marcadas** — inclusive a ponte
de banco, com `AGENT_DATABASE_TARGETS` cobrindo as redes do Docker
(`172.16.0.0/12` e `192.168.0.0/16`, portas 5432 e 3306), o que já permite o
backup dos bancos dos containers daquele host — e o operador desmarca o que não
quer; o comando de instalação (ou o script da VPN) sai com a escolha. O binário
sem `AGENT_ALLOW` continua no padrão conservador
(`read,lifecycle,monitor,discovery`). Depois de instalada, a política só muda
no `agent.env` do host: a central não consegue ampliá-la. `AGENT_DEVICE_CIDRS` restringe ainda mais os alvos de
`device_io` e `throughput`; IP público nunca é alvo.

**Imagem do agente.** O `docker run` exibido usa
`ghcr.io/maxupunk/netmonitor-agent:latest`, publicada junto com a da central
pelo workflow `.github/workflows/docker-images.yml` (amd64 e arm64, com teste
de fumaça antes de publicar) a cada release. Para fixar uma versão ou usar outro registry, defina `AGENT_IMAGE` na
central (ex.: `ghcr.io/maxupunk/netmonitor-agent:1.0.0`). A instalação systemd
não depende da imagem: baixa o binário da própria central.

## Frontend — comandos (`cd frontend`)

```powershell
flutter pub get
flutter run -d chrome
dart format --output=none --set-exit-if-changed lib test
flutter analyze
flutter test
flutter build web --release --no-web-resources-cdn
flutter build apk --release
```

Os mesmos atalhos existem na raiz via `package.json`: `npm run dev:frontend`,
`lint:frontend`, `format:frontend`, `format:check`, `test:frontend`,
`build:frontend` e `build:android`.

## Configuração

Na instalação Docker, as variáveis estão no [guia de instalação](docs/instalacao_docker.md#personalizar). A configuração viva
do backend está em `backend/config/{development,test,production}.yaml`;
o `.env` apenas preenche os `get_env(...)` desses arquivos e as substituições do
compose. O banco é apontado por **`DATABASE_URL`** (uma URL só, não campos
separados). No compose ela aponta para o serviço `postgres` (PostgreSQL 18,
[ADR 020](docs/adr/020-postgresql-padrao-do-container.md)), e os logs de syslog
vão para o banco `netmonitor_logs` do mesmo servidor. A senha do banco é
sorteada no primeiro boot (ou vem da `POSTGRES_PASSWORD` do `.env`) e chega à
API pelo `PGPASSFILE`, fora da URL. Fora dos testes o NetMonitor roda **só em
PostgreSQL** — o boot recusa uma URL SQLite; quem roda a imagem sem compose
aponta a `DATABASE_URL` para um PostgreSQL externo. Em desenvolvimento,
`docker compose -f docker-compose.dev.yml up -d` sobe o banco que o
`development.yaml` espera (127.0.0.1:15432). Ao subir via `docker run` sem compose com a VPN habilitada,
inclua `--cap-add=NET_ADMIN` e, em hosts sem módulo `wireguard` no kernel,
`--device-cgroup-rule='c 10:200 rwm'` para o túnel em userspace. O código continua valendo nos dois dialetos porque a suíte de testes roda em SQLite.
