# ADR 033 — Atualização sob demanda do agente pela central

## Status

**Aceito e implementado** (2026-12-18). Estende o [ADR 031](031-autoatualizacao-do-agente.md) (autoatualização do agente recusado por versão) e o [ADR 011](011-agente-remoto.md) sem subir `PROTOCOL_VERSION`.

## Contexto

O ADR 031 resolveu a atualização automática quando o protocolo muda (`Close` 4426), mas mudanças internas no binário do agente que não alteram o protocolo — como a mudança do padrão de `AGENT_RUNNER_MAX` de 2 para 32 no [ADR 029](029-runners-github-pelo-agente.md) — não disparavam a autoatualização. Além disso:

- tanto a central quanto os agentes declaravam apenas `CARGO_PKG_VERSION` (`0.1.0`), impedindo distinguir builds na tela ou detectar quais agentes estavam defasados;
- operadores precisavam entrar por SSH em cada servidor remoto e reinstalar o agente manualmente mesmo quando a central já publicava o binário novo em `/api/agents/download/{arch}`.

## Decisão

### 1. Identidade de build unificada (central e agente)

- `netmonitor_core::build::app_version()` formata `{BUILD_VERSION ou CARGO_PKG_VERSION} ({BUILD_SHA curto de 7 ou dev})`, injetado no `Dockerfile` (`ARG BUILD_VERSION` / `ARG BUILD_SHA` em `rust-base`, compartilhado pelos estágios `builder` e `agent-builder`) e preenchido no `docker-images.yml` com `RELEASE_TAG` e `github.sha`.
- O agente passa a enviar `netmonitor_core::build::app_version()` em `Hello.agent_version` (mesmo campo de texto, sem alteração de protocolo).
- `GET /api/agents/release` ganha o campo aditivo `build` (`Option<String>`) com `app_version()`.
- `AgentView` e o evento `probe:status` passam a incluir `centralVersion` e `updateAvailable` (`connected` e versão diferente da central; o agente mais novo que ela não é oferecido, porque a atualização nunca rebaixa).

### 2. Sinal `Close` 4427 (camada WebSocket, fora do envelope)

- Novo código `agent_protocol::CLOSE_UPDATE_REQUESTED = 4427` na camada WebSocket, fora do envelope, preservando `PROTOCOL_VERSION = 12`.
- `AgentSession::request_update()` marca o pedido e encerra a sessão; `connection::serve` devolve `ServeOutcome::UpdateRequested` e o controller envia o quadro `Close { code: 4427 }`.
- Ao receber 4427, o agente chama `update::prepare_requested`, que consulta `/api/agents/release`, calcula o SHA-256 do próprio executável em stream (`std::env::current_exe()`) e decide pela função pura `plan_requested`:
  - recusa se `release.protocol < own_protocol` ou `compare_release(release.build, own_build) == Less` (nunca rebaixa);
  - pula se o SHA-256 já bate com o anunciado;
  - caso contrário, reutiliza o mesmo `download`/`verify`/`make_executable` + diretório `<AGENT_STATE_DIR>/update/` + `execve` do ADR 031 (gravando o marcador `requested_build` para permitir staged de mesmo protocolo com build diferente, mantendo `NETMONITOR_AGENT_STAGED` contra laço).
- `AGENT_AUTO_UPDATE=false` continua soberano: o agente ignora o pedido e reconecta normalmente.

### 3. Orquestração sequencial na central (um por vez, para na primeira falha)

- Serviço `services/agents/updates.rs` com `AgentUpdateManager` no `shared_store` (sem `static`, [ADR 028](028-hexagonal-onde-sim-onde-nao.md)), rodando no mesmo processo do `AgentHub`.
- Rotas administrativas (somente admin de Servidores):
  - `POST /api/agents/{id}/update` — atualiza um servidor específico;
  - `POST /api/agents/update-all` — atualiza todos os servidores online desatualizados;
  - `POST /api/agents/update/cancel` — cancela os restantes após o item atual terminar.
- Apenas um lote por vez (`409 Conflict`). Ordem fixa: remotos por nome primeiro, agente local por último.
- Para cada agente: dispara `request_update()`, aguarda a nova sessão (`AgentHub::wait_for_replacement`, prazo de 3 min) e confirma que a versão anunciada no `Hello` bate com `app_version()`. Se falhar, expirar ou voltar na versão antiga, marca `failed`, registra auditoria e **interrompe o lote** marcando os restantes como `skipped`.
- Progresso em tempo real exclusivo via SSE no tópico `agents:update` (snapshot `agent-update`, esquecido ao final após publicar o estado encerrado).

## Consequências

- **Uma última reinstalação**: agentes instalados antes deste ADR não conhecem o código 4427; ao disparar a atualização neles, voltarão na versão antiga e a central exibirá a orientação clara para reinstalá-los uma única vez pelo **Código de instalação**. Depois disso, todas as atualizações passam a ser feitas pela interface (individual ou **Atualizar todos**).
- **Segurança mantida**: nenhuma porta aberta no agente, nenhum serviço root no host, download exclusivo da central com conferência de tamanho e SHA-256, `AGENT_AUTO_UPDATE=false` respeitado e proibição estrita de rebaixamento.

## Adendo (2026-12-25) — `noexec` no StateDirectory

No systemd 257 (Debian 13), o `StateDirectory` de um serviço com `DynamicUser=yes` é montado com `noexec`: o binário era baixado e conferido, mas o `execve` devolvia `Permission denied` e o agente voltava na versão antiga. A unit passa a declarar `ExecPaths=/var/lib/netmonitor-agent`; o resto do sandbox não muda.

O agente não altera a própria unit (não é root), então a instalação anterior precisa de uma reinstalação ou, sem reinstalar, de um drop-in como root:

```bash
mkdir -p /etc/systemd/system/netmonitor-agent.service.d
printf '[Service]\nExecPaths=/var/lib/netmonitor-agent\n' > /etc/systemd/system/netmonitor-agent.service.d/exec.conf
systemctl daemon-reload && systemctl restart netmonitor-agent
```
