# ADR 031 — Autoatualização do agente recusado por versão

## Status

**Aceito** (2026-12-07). Estende o [ADR 011](011-agente-remoto.md) (agente só de saída, handshake estrito) sem mudar `PROTOCOL_VERSION`: o sinal novo vive na camada do WebSocket, fora do envelope, para valer entre quaisquer duas versões. Migration `m20261207_000002_probe_protocol_refusal` (duas colunas anuláveis em `probes`).

## Contexto

Em 2026-12-04 a central subiu para o protocolo 11 e o agente do `srv-hostinger` ficou no 7. O handshake é estrito (ADR 011): a central recusou o agente **433 vezes** em três dias. O túnel da VPN continuou de pé — o ping em `10.8.0.2` respondia —, a tela só mostrava "Desconectado" e o motivo existia apenas no log da central. Os backups que passam pela ponte desse agente falharam até alguém reinstalá-lo à mão.

Duas falhas, então: o operador não sabia **por que** o agente estava fora, e o agente não tinha como sair sozinho da situação.

## Decisão

### 1. A central registra e explica a recusa

- `connection::serve`, ao recusar por versão (`HandshakeError::Protocol`), grava `probes.refused_protocol` e `probes.refused_at` e publica `probe:status`. A conexão aceita (`mark_connected`) limpa as duas.
- `AgentView.refusal` (`AgentRefusalView`: protocolo do agente, da central, qual lado é o mais antigo e quando) vai na API e no evento SSE — sempre presente no evento, nulo quando não há recusa, para a tela limpar o aviso na reconexão sem consultar a API.
- A tela de servidores remotos troca "Desconectado" por **"Agente desatualizado"** (ou **"Central desatualizada"**, quando o agente é o mais novo) e explica o que acontece, com o atalho para o código de instalação.

### 2. A central diz ao agente por que fechou

Antes de fechar, a central manda o quadro `Close` com o código **4426** (`agent_protocol::CLOSE_OUTDATED`) e a razão `"protocolo N"`. O código é da camada do WebSocket, não do envelope — por isso não depende de as duas pontas falarem o mesmo protocolo e não exige subir `PROTOCOL_VERSION` nem criar "recursos opcionais" no handshake.

### 3. O agente se atualiza pela própria central

Ao receber 4426, o agente (`agent_runtime::update`):

1. lê `GET /api/agents/release` — público como o `install.sh` e o download: protocolo da central e, por arquitetura, SHA-256 e tamanho do binário de `AGENT_DIST_DIR` (hash calculado uma vez por arquivo publicado);
2. **só segue se a central for mais nova**; nunca se rebaixa (central mais velha é atualização da central);
3. baixa o binário pela mesma `/api/agents/download/{arch}` da instalação para `<AGENT_STATE_DIR>/update/`, confere tamanho e SHA-256 e só então grava ao lado a versão de protocolo dele;
4. sai do laço (o outbox chega ao disco) e se **reexecuta** com o binário novo (`execve`, mesmo PID).

Na partida, o binário instalado executa o preparado **só se ele for mais novo**; se o instalado já o alcançou (reinstalação, imagem nova do container), o preparado é apagado. `NETMONITOR_AGENT_STAGED` impede o laço de reexecução, e o preparado que não fica de pé em 5 partidas é descartado e não volta sozinho. Falha no download espera 15 minutos antes de tentar de novo — a recusa se repete a cada reconexão e o binário tem dezenas de MB.

`AGENT_AUTO_UPDATE=false` desliga a autoatualização (o aviso na tela continua).

## Por que assim

- **Sem root no host.** O binário novo mora no diretório de estado do agente e roda com o mesmo sandbox da unit (`DynamicUser`, `ProtectSystem=strict`) ou do container. Um serviço root que trocasse `/usr/local/bin` foi descartado: mais uma peça privilegiada no host para ganhar o mesmo resultado.
- **Um mecanismo só** para a instalação systemd e a de container: as duas têm o diretório de estado persistente (`StateDirectory` / volume `agent-state`) e o binário é estático (musl).
- **Mesma origem da instalação.** O agente já confia na central para o `install.sh` e o binário; o hash confere a integridade do que chegou (download truncado, proxy no caminho), não substitui essa confiança.
- **Só disca para fora** (ADR 011): o agente consulta e baixa; a central nunca o chama.

## Consequências

- Agentes instalados antes deste ADR não entendem o 4426: precisam de **uma** reinstalação para ganhar a autoatualização. A tela diz isso.
- O binário em `/usr/local/bin` (ou o da imagem) pode ficar para trás do que roda; a versão em uso é a do `Hello` (`probes.version`), como sempre.
- A central passa a ser a fonte de verdade da versão do agente: publicar a central nova publica o agente novo, e os agentes acompanham sozinhos.

## Adendo (2026-12-18) — Atualização sob demanda (ADR 033)

Estendido pelo [ADR 033](033-atualizacao-do-agente-sob-demanda.md): além da recusa por protocolo (`Close` 4426), o operador pode solicitar a atualização de um agente específico ou de todos os desatualizados (um por vez, parando na primeira falha) pela tela **Servidores remotos** (`/remote-servers`). A central envia o quadro `Close` **4427** (`CLOSE_UPDATE_REQUESTED`), e o agente reaproveita o mesmo mecanismo de download conferido por SHA-256, sem rebaixar e respeitando `AGENT_AUTO_UPDATE=false`.
