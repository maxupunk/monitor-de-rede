# ADR 026 — Mover ou copiar um container ou um projeto entre servidores

## Status

**Aceito** (2026-11-30) **e implementado**. Proposto em 2026-11-29. Estende o
ADR 011 (agente remoto), o ADR 014 (Docker de todo host pelo agente) e o ADR
021 (stacks em `AGENT_STACKS_DIR`). Não muda nenhuma fronteira do AGENTS §7:
só reaproveita as que já existem.

Decisões do produto, tomadas na revisão da proposta:

1. A origem derrubada fica guardada **7 dias** por padrão, **ou até o operador
   limpar** (sem prazo). Vencido o prazo, o sistema avisa; nunca remove nada
   sozinho.
2. O projeto **pode ser renomeado** no destino. No mesmo servidor, isso
   permite clonar ao lado da origem.
3. O destino **pode usar um `.env` diferente**: o assistente mostra o `.env`
   reconstruído, e o operador troca o que precisar (senhas, URLs).

Segunda rodada (2026-11-30), depois da entrevista sobre o que tinha ficado de
fora — tudo implementado:

4. **Agendar**: por data e hora. No horário, a conferência roda de novo; se
   algo bloquear (agente fora do ar, porta ocupada), ela tenta a cada minuto
   por até **30 minutos** e então desiste avisando, sem mexer em nada (§9).
5. **IA**: consulta e **decide** (derrubar, manter as duas, desfazer, cancelar
   o agendamento), sempre com confirmação; **começar** e **remover de vez**
   ficam só na tela (§10).
6. **Volumes grandes**: `rsync` em duas passadas, como **opção no
   assistente** do modo Mover (§11). A imagem do `rsync` vem da central, sem
   internet no host.
7. A decisão sobre a origem **nunca** é automática, nem na migração agendada.

## Contexto

Hoje, para mudar um projeto de servidor (trocar de VPS, sair de uma máquina
que está acabando o disco, levar um cliente para um host próprio), o operador
faz tudo à mão: SSH na origem, `docker compose down`, `tar` dos volumes, `scp`,
copiar o `docker-compose.yml` e o `.env`, `docker compose up` no destino, e
torcer para não ter esquecido nada. Os erros são sempre os mesmos: um volume
que ficou para trás, a cópia de um banco que estava gravando, uma porta que já
estava ocupada no destino, um `.env` mandado por chat, ou a origem derrubada
antes de alguém conferir que o destino subiu.

O NetMonitor já tinha quase todas as peças, e todas do lado seguro da
fronteira:

| Peça | Onde | O que já fazia |
|---|---|---|
| Agente em cada host, só de saída | ADR 011 | os dois servidores falam com a central, nunca um com o outro |
| Exportar volume | `Command::VolumeExport` (protocolo 3) | o tar de um volume em `TunnelFrame`s, com janela de crédito |
| Entregar imagem | `Command::ImageImport` (protocolo 7) | a central manda um tar para o `docker load` do host |
| Stack numa raiz só | `DockerCall::StackDeploy` (ADR 021) | escreve em `AGENT_STACKS_DIR`, `.env` `0600`, `up --wait` |
| Proteção | `docker/protection.rs` | `com.netmonitor.protected=true` nunca é parado nem removido |

## Decisão

### 1. O compose do destino é reconstruído da Engine, e o container vira projeto

O compose do destino **não é lido do disco da origem**. O agente em container
não enxerga as pastas dos projetos do host, e um container avulso (`docker
run`) nem tem arquivo. A central o **reconstrói da Engine** por uma função pura
(`docker/transfers/synthesis.rs`), a partir do `inspect` dos containers, das
imagens, dos volumes e das redes da origem.

- **Só entra o que difere da imagem**: ambiente, comando, entrypoint,
  usuário, `working_dir`, labels e healthcheck que a imagem já traz ficam de
  fora. Também entram portas, volumes, `tmpfs`, redes com aliases,
  `network_mode`, `restart`, `depends_on` (pela label do compose), `cap_add`,
  `cap_drop`, `devices`, `privileged`, `extra_hosts`, `dns`, `security_opt`,
  `sysctls`, `shm_size`, `mem_limit`, `cpus`, `logging`, `stop_signal`,
  `stop_grace_period`, `init` e `scale` (réplicas).
- **As variáveis vão para o `.env`**, e o compose as referencia por
  `${NOME}`. A mesma chave com valores diferentes em dois serviços vira
  `SERVICO_CHAVE`. Valor que o `.env` não guarda sem ambiguidade (quebra de
  linha, ou aspas simples junto com caractere especial) fica no compose. Todo
  texto literal tem o `$` dobrado, porque o compose interpola qualquer string.
- **A imagem vai pelo digest exato** quando veio de um registry
  (`postgres:16@sha256:…`). A que só existe na origem é levada pela central.
- **Volumes do compose** acompanham o projeto renomeado (`sgc_pgdata` →
  `novo_pgdata`). Volume com nome próprio mantém o nome e vira `external`.
  Volume anônimo vira volume nomeado, para os dados não se perderem.

Um container avulso vira um projeto de um serviço, pelo mesmo caminho (DRY), e
ganha o que o projeto já tem: arquivo versionável no destino, `up --wait` e o
desfazer. O operador vê e pode editar o compose e o `.env` antes de
confirmar.

### 2. Quem faz o quê

| Peça | Faz | Nunca faz |
|---|---|---|
| Central | confere, reconstrói o compose, guarda compose e `.env` cifrados, **retransmite** volumes e imagens, conduz as etapas, registra e avisa | executar `docker`, montar o socket, abrir conexão para um agente |
| Agente de origem | entrega o `inspect`, o tar dos volumes e o `docker save` das imagens locais; para, religa e remove os containers dela | falar com o destino |
| Agente de destino | grava a stack em `AGENT_STACKS_DIR` (`StackSource::Inline`), carrega imagens, grava volumes, sobe com `--wait` | gravar por cima de um volume com dados |
| Operador | escolhe o destino, o nome, o modo e o `.env`; confere o destino no ar e **decide** sobre a origem | — |

Os bytes vão **origem → central → destino**, cada perna no WebSocket do seu
agente, com a janela de crédito que já existe: o destino lento segura a
origem, e a central não grava nada em disco. A central calcula o SHA-256 do
que retransmite; o destino calcula o do que gravou; os dois têm de bater
(`relay::verify`).

**Desvio da proposta:** a imagem local não passa pelo registry da central (ADR
022). O `docker save` da origem vai direto ao `ImageImport` do destino, pela
mesma retransmissão. Assim o registry não guarda imagens que ninguém
publicou, e não há uma perna a mais.

### 3. As etapas

```
Conferir ─▶ Preparar destino ─▶ [Parar origem] ─▶ Copiar volumes ─▶ Subir destino ─▶ Decidir
```

1. **Conferir** (só leitura, `plan.rs`, puro). Cada item é `ok`, `aviso` ou
   `bloqueio`, com o que fazer:
   - agentes online, com Docker e compose; as permissões de cada lado,
     com o trecho de `AGENT_ALLOW` a liberar;
   - projeto já existente no destino, raiz das stacks não pronta,
     `container_name` repetido, porta do host ocupada, volume com o mesmo
     nome;
   - arquitetura diferente: bloqueio se alguma imagem vai da origem, aviso
     se todas vêm do registry;
   - bind mount (a pasta não viaja), `privileged`/`devices`, rede do host
     (avisos); `network_mode: container:` fora da migração (bloqueio);
   - projeto da instalação NetMonitor (bloqueio);
   - banco copiado no modo Clonar (aviso);
   - projeto publicado pelo deploy contínuo (aviso, ver §5).

   A conferência roda sobre o **compose final**: se o operador editou, é o
   texto editado que vale. Ela roda de novo ao começar.
2. **Preparar o destino**, com a origem no ar: cria as redes externas que
   faltam e leva as imagens locais.
3. **Parar a origem** (só no modo Mover): a política de reinício vira `no`
   **antes** do `stop`, para um reboot do host não religar a cópia antiga.
4. **Copiar os volumes**, conferidos por SHA-256.
5. **Subir o destino**: `StackDeploy` com a stack `Inline` (o compose e o
   `.env` `0600`), `--pull never` para o que veio da origem e `up --wait`. Se
   o destino não alcança o registry (rede, credencial), a central leva aquelas
   imagens da origem, fixa-as pelo nome no compose e tenta mais uma vez.
6. **Decidir**: o destino fica no ar e a origem, intacta. Nada é derrubado
   sem o operador.

**Qualquer falha devolve a origem**: a política de reinício e os containers
que rodavam voltam, e o destino perde os containers e os volumes que a
migração criou — só os volumes com a marca dela (`com.netmonitor.transfer`),
nunca um que já estava lá. Quem executa uma migração grava um **sinal de
vida** a cada 30 s; a rotina do líder (a cada minuto) devolve a origem das
que ficaram 3 min sem sinal — o processo caiu ou a central reiniciou —, e
nunca toca numa que outro processo ainda executa (ADR 025).

### 4. Dois modos de cópia, com o seguro por padrão

| Modo | O que acontece com a origem | Quando usar |
|---|---|---|
| **Mover** (padrão) | para antes da cópia dos volumes: consistente | trocar de servidor de verdade |
| **Mover com parada mínima (`rsync`)** | segue no ar na cópia quente, para só durante a diferença | volume grande (§11) |
| **Clonar sem parar** | segue no ar; os volumes são copiados quentes | homologação, um segundo ambiente |

No modo Clonar, a conferência avisa em destaque quando há imagem de banco
(`postgres`, `mysql`, `mariadb`, `mongo`, `redis`, …).

### 5. A decisão sobre a origem: em dois tempos e reversível até o fim

| Estado | Ações |
|---|---|
| **Destino no ar** (`awaiting_decision`) | **Derrubar a origem** (para e não religa; vira *guardada*) · **Manter as duas** (no modo Mover, religa a origem) · **Desfazer** |
| **Origem guardada** (`source_retired`) | **Remover a origem de vez** (digitando o nome; volumes só se marcados, e só os que o destino prova que ainda tem: sem essa prova o da origem fica) · **Desfazer (religar a origem)** |
| **Agendada** (`scheduled`) | **Cancelar o agendamento** |
| `completed`, `undone`, `failed`, `cancelled` | — (histórico) |

- **Desfazer** tira do destino os containers e os volumes copiados e religa a
  origem com a política de reinício que ela tinha.
- O prazo da origem guardada é escolhido no assistente (7 dias ou até
  limpar) e pode ser trocado ao derrubar. Vencido, a rotina do líder avisa
  uma vez, pelos canais e pelo Web Push. Nada é removido sozinho.
- **O que acompanha a origem** (`followers.rs`): os monitores de container
  que vigiam os containers dela e o alvo do deploy contínuo que a publica.
  Depois do destino no ar, o cartão lista esses itens, e **Apontar para o
  destino** muda tudo numa transação. O monitor passa a vigiar o container
  com o nome novo (o padrão do compose acompanha o projeto renomeado), e o
  alvo do deploy passa a publicar no host e no projeto do destino. A
  migração não cria um segundo dono.
- DNS e proxy reverso ficam com o operador. O cartão lembra disso.

### 6. Protocolos 8 e 9 e a permissão `migrate`

`PROTOCOL_VERSION` sobe para **8** (o handshake é estrito). Tudo entra no enum
fechado de `agent-protocol`:

| Comando | Lado | Permissão | O que faz |
|---|---|---|---|
| `Command::ImageSave { request }` | origem | `migrate` | o `docker save` de uma imagem, só de ida, pela ponte |
| `Command::VolumeImport { request }` | destino | `migrate` | grava um volume a partir do tar (container auxiliar efêmero). Recusa volume com dados sem `replace`. Responde pela ponte com o `VolumeImportReport` (bytes e SHA-256) |
| `StackDeployRequest.source: StackSource::Git \| Inline { files }` | destino | `deploy` | grava a stack sem `git`. `Inline` aceita só caminho relativo, sem `..` nem `.env`, até 1 MiB por arquivo, e não poda imagens |
| `ContainerAction::SetRestartPolicy { policy }` | origem | `lifecycle` | troca a política de reinício sem recriar o container |
| `Command::VolumeSync { request }` (**protocolo 9**) | os dois | `migrate` | uma passada do `rsync`: um auxiliar sem rede ligado à ponte pela entrada e saída padrão (§11) |
| `DockerCall::DiskUsage` (**protocolo 9**) | origem | `read` | o tamanho dos volumes, para a conferência estimar a cópia e o espaço |

O `StackDeploy` continua sendo **a única** operação que escreve em
`AGENT_STACKS_DIR`. A `migrate` fica **fora do padrão** dos agentes remotos. O
agente local já a traz em `LOCAL_AGENT_ALLOW`, ao lado de `deploy` e `build`.

**Desvio da proposta:** não existe `DockerCall::ComposeExport`. O compose é
reconstruído pela central (§1), com as consultas de leitura que já existiam.

### 7. Onde o código mora

Tudo na área **Servidores** (ADR 017), sem tocar no Núcleo além dos registros
de sempre (tabela, catálogo do backup, tipo de auditoria):

- `crates/agent-protocol/src/docker/transfers.rs`: os pedidos e as
  validações dos dois lados.
- `crates/servers/src/docker/volume_import.rs`: as pontas no agente
  (gravar volume, `docker save`).
- `crates/servers/src/docker/transfers/`:
  - `synthesis.rs` (puro, com snapshot);
  - `compose_file.rs` (puro: ler o compose final, fixar imagens);
  - `plan.rs` (puro);
  - `facts.rs`;
  - `relay.rs`;
  - `runner.rs` (etapas, decisões, rotina do líder);
  - `followers.rs`;
  - `repository.rs`;
  - `events.rs`.
- `controllers/docker_transfers.rs`: `/api/docker/transfers` (lista,
  `plan`, começar, `{id}`, `log`, `files`, `followers`, `repoint` e as quatro
  decisões).
- Migration `m20261130_000001_docker_transfers`: uma tabela,
  `docker_transfers`. O compose e o `.env` vão cifrados com a
  `ENCRYPTION_KEY`; o que copiar (`spec`) vai em claro, sem segredo.
- O andamento vai **só por SSE**: `docker:transfer` (snapshot por migração,
  esquecido ao terminar) e `docker:transfer-log` (linhas do console).
- Papel: ver é de quem tem a área; conferir, começar, decidir e ver
  `/files` são do **administrador** da área (ADR 019). Toda ação é
  auditada como `docker_transfer`.
- Tela: aba **Docker → Migrações** (`/docker/transfers`). Os pontos de
  entrada são **Mover para outro servidor** no cartão do projeto (aba
  Projetos) e **Copiar para outro servidor** no detalhe do container.

### 8. Alternativas descartadas

- **Agente falando direto com agente** (mais rápido): um dos dois teria que
  aceitar conexão, e isso quebra o ADR 011.
- **Ler o compose do disco da origem**: o agente em container não enxerga as
  pastas do host, e o container avulso não tem arquivo.
- **`docker commit` / `docker export` do container**: perde os volumes, gera
  uma imagem que ninguém sabe reproduzir, e não resolve o projeto.
- **`rsync`/SSH pela central**: exige credencial SSH dos servidores na central
  e um caminho de escrita no host fora de `AGENT_STACKS_DIR`.
- **Migração ao vivo (CRIU, checkpoint)**: experimental no Docker e dependente
  de kernel. A parada curta do modo Mover resolve o caso real.

### 9. Agendamento

- O assistente oferece **Agora** ou **Agendar…** (dia e hora, de 1 minuto a
  30 dias à frente). A migração nasce `scheduled`, com o compose e o `.env`
  já conferidos e cifrados.
- A rotina do líder (a cada minuto) pega as que chegaram no horário,
  **confere de novo** com o compose e o `.env` aprovados e o estado atual dos
  dois hosts, renova o que copiar (os containers podem ter sido recriados) e
  começa. Bloqueio ou agente fora do ar: grava "Esperando para começar:
  motivo" e tenta no minuto seguinte; passados **30 minutos**, falha com o
  motivo e avisa, sem ter mexido em nada. Uma central que ficou fora do ar
  no horário cai na mesma regra.
- Uma agendada conta como migração ativa: outra sobre a mesma origem ou o
  mesmo projeto de destino espera. Ela pode ser cancelada até começar.

### 10. A IA

Duas ferramentas no grupo `docker` (o teto do prompt fixo subiu de 3.035
para 3.045 tokens, com a justificativa no teste do orçamento):

- `get_docker_transfers` — consulta, sem compose nem `.env`;
- `docker_transfer_action` — `retire_source`, `keep_both`, `undo`,
  `cancel_schedule`: risco alto (sempre confirma), só do administrador,
  nunca vira tarefa agendada e não aparece no MCP. Começar e remover de vez
  não existem nela; a IA leva o usuário à tela.

### 11. `rsync` em duas passadas

- **Fluxo (modo Mover):** preparar → **cópia quente** (origem no ar; arquivo
  que some no meio, o código 24, não é erro) → parar a origem → **só a
  diferença** → subir o destino. A parada vira segundos ou poucos minutos,
  mesmo num volume grande. Se a rodada quente levou mais de 1 min, a
  diferença acumulada nela tende a ser grande, e a central faz mais uma
  rodada quente antes de parar (no máximo três): a passada final só copia o
  que mudou durante a última quente (`runner::another_hot_pass`).
- **Transporte:** em cada host, um container auxiliar `netmonitor-rsync`
  **sem rede**, com o volume em `/volume` (só leitura na origem). O agente liga
  a entrada e a saída padrão dele à ponte, e a central copia os bytes entre
  as duas pontes nos dois sentidos — os agentes nunca se falam. A origem roda
  o cliente; a "shell remota" dele manda ao destino um cabeçalho de 256 bytes
  com o comando do servidor e faz o relé com `dd`. O destino confere que é um
  `rsync --server` só com opções e com o destino `/volume/` antes de
  executar, e só grava num volume vazio ou no que esta migração criou (label
  `com.netmonitor.transfer`). O `rsync` confere cada arquivo transferido.
- **Aprendido na Engine de verdade** (`volume_sync::tests::rsync_de_verdade_*`):
  o `cat` do BusyBox não serve de relé para o `rsync`; o modo daemon pela
  shell remota não aceita relé na entrada; o cliente precisa de
  `--blocking-io`; o `read` do `sh` consome bytes além da linha; e fechar só a
  escrita do attach não dá EOF ao container (largar a conexão inteira dá,
  com `StdinOnce`). Na central, as duas pontes são `bridge::open_raw`: o
  fim de um sentido aparece na hora e o resultado do agente vem depois, no
  `finish()` — se a ponte segurasse o fim até o resultado, o `rsync`, que
  conversa nos dois sentidos, travaria.
- **Queda no meio de uma passada** (testado na Engine de verdade, pelas
  pontes do canal): os auxiliares saem dos dois hosts e o volume parcial do
  destino fica com a marca da migração — é ela que autoriza a limpeza na
  devolução. Quem executa a migração grava um sinal de vida a cada 30 s; a
  rotina do líder só dá como interrompida a que ficou 3 min sem ele, devolve
  a origem e marca a falha com o motivo.
- **Nenhum auxiliar esquecido:** o agente remove todo auxiliar (`rsync`,
  exportação, gravação, limpeza de log) insistindo — até cinco vezes, com o
  teto das ações de ciclo de vida (`docker::remove_helper`); com a Engine
  carregada, uma remoção só, no teto de 12 s, falhava calada e deixava o
  container no host. E a abertura de um auxiliar roda até o fim numa tarefa
  própria (`docker::to_completion`): a central desistindo entre criar e
  iniciar deixava um container `Created` prendendo o volume (o teste de
  queda no meio da passada achou). Criar, ligar e conferir volume e imagem
  de um auxiliar também usam esse teto (`docker::helper_call`), não o de
  12 s das consultas: com outros containers subindo no host, a cópia não
  cai por uma Engine lenta. O cliente da Engine guardado no processo é
  recriado quando o runtime que o abriu acaba. O que ainda assim sobrar (o agente caiu no meio), a
  próxima passada naquele host leva: os auxiliares têm o label
  `com.netmonitor.helper=rsync`, e é sobra o parado há mais de 2 min (o
  código de saída já foi lido) ou o criado e nunca iniciado há mais de
  10 min. Um em andamento nunca é tocado.
- **A imagem, uma por arquitetura:** a imagem da central traz o sistema de
  arquivos de um Alpine com `rsync` para toda arquitetura em que o Alpine e
  a Engine existem — `x86_64`, `aarch64`, `armv7l`, `armv6l`, `ppc64le`,
  `s390x` e `riscv64`, cada tar com o nome que a Engine informa (estágio
  `rsync-rootfs` do Dockerfile, em `/app/rsync/<arquitetura>.tar`; fora do
  container, a pasta de `RSYNC_ROOTFS_DIR`). O `apk --root --arch
  --no-scripts` instala sem executar nada, com as chaves de assinatura da
  própria arquitetura — por isso o arm64 é montado numa máquina amd64. A
  central monta o tar num arquivo do `docker load` (`rsync_image.rs`, puro e
  determinístico: a tag é o começo do SHA-256 da camada) e entrega a cada
  host, pelo `ImageImport`, a da arquitetura que a Engine dele informa —
  origem e destino podem ser de arquiteturas diferentes.
- **Por que não pelo registry** (a entrevista escolheu "imagem própria no
  registry", e o que se queria — uma imagem nossa, que não depende do Docker
  Hub nem de internet no host — está mantido): nenhum host baixa do registry
  da central, porque o host nunca chama a central (ADR 022/023 — até a
  imagem de um deploy viaja pelo canal do agente, `ImageExport`/
  `ImageImport`). Passar pelo registry só acrescentaria um repositório que
  pertence a uma aplicação de deploy, com varredura e cota, para o mesmo
  caminho final; a imagem do auxiliar vai direto pelo `ImageImport`.
- **Limites:** um host de arquitetura que a central não traz (ex.: `mips64`)
  tem o `rsync` bloqueado na conferência, com o motivo; a cópia direta
  continua valendo. A conferência mostra o tamanho dos volumes (`DiskUsage`)
  e avisa quando pode faltar espaço no destino.

## Consequências

- **Protocolos 8 e 9**: central e agentes sobem juntos, como em toda versão.
- A central guarda uma cópia cifrada do compose e do `.env` de cada migração
  (o histórico).
- A vazão é limitada pela perna mais lenta entre os agentes e a central. Na
  cópia direta do modo Mover, a parada dura a cópia inteira dos volumes; com
  o `rsync`, só a diferença final.
- Bind mounts ficam de fora de propósito: a conferência diz quais são.
- Testes:
  - unitários puros: reconstrução com snapshot, conferência, leitura do
    compose, retransmissão com SHA-256, nomes e prazos;
  - de requisição com dois agentes em memória: mover e remover de vez,
    falha que devolve a origem, desfazer, papéis, monitores apontados para o
    destino, agendar (começar no horário, esperar e desistir, cancelar) e o
    `rsync` em duas passadas (a ordem quente → parada → diferença, com
    origem e destino de arquiteturas diferentes recebendo cada um a sua
    imagem), o agente que cai no horário de uma agendada e a recuperação
    que só toca a migração sem sinal de vida;
  - na Engine de verdade (`#[ignore]`): o volume de ida e volta pelo tar e o
    `rsync` em duas passadas com arquivo novo, apagado, alterado, dono e
    link preservados, direto e pelas pontes do canal — inclusive caindo no
    meio de uma passada;
  - na tela: o snapshot SSE atualiza o estado sem chamar a API, e os botões
    certos em cada estado.

## Adendo (2026-12-22) — Containers em migração e volumes copiados

- Enquanto a migração segura um container, a atualização de imagens não mexe
  nele: a automática espera, a pedida à mão é cancelada com o motivo.
- Cada volume guarda se foi copiado (`copied`). Remover a origem apaga só os
  copiados, e a confirmação diz quais ficam.
- Container com `--rm` é recusado: parado, a Engine o apaga e não sobraria
  origem para devolver.

## Adendo (2026-12-23) — Cancelar uma migração em andamento

O administrador pode cancelar enquanto a migração está `running`
(`POST /api/docker/transfers/{id}/abort`). O pedido é gravado primeiro — a
`stage` vira `cancelling`, e nenhuma etapa posterior nem o "destino no ar" a
substitui — e só então interrompe quem executa. É o caminho de desfazer de uma
falha, com o estado final `cancelled`.

| Etapa | O que cancelar faz | Origem |
|---|---|---|
| `prepare` | larga a imagem a caminho; remove as redes externas que criou | nem parou |
| `stop_source` | espera o `stop` do container da vez e não para os outros | religada |
| `copy_volumes`, `final_sync` | para a cópia, espera o auxiliar largar o volume e remove o parcial | religada (na cópia quente e no Clonar, nem parou) |
| `start_target`, `verify` | espera o `up` do agente responder e remove os containers | religada |
| destino no ar em diante | recusado (`409`): é "Desfazer" | — |
| agendada, terminada, já falhando | recusado (`409`), com o motivo | — |

- **O `up` não é cortado.** O agente não confirma quando parou de criar
  containers; religar a origem nesse meio deixaria as duas cópias gravando.
- **No destino sai só o que tem prova:** o volume com a marca
  `com.netmonitor.transfer` desta migração; a rede externa anotada em
  `TransferSpec.created_networks`; o container cujo `working_dir` é a pasta da
  stack que ela gravou, sem um repositório dentro. O resto fica e é dito no
  cartão. Vale também para a devolução depois de uma falha. Os caminhos da pasta
  são lidos e gravados antes do `up` (`TransferSpec.target_dirs`): disco cheio ou
  só leitura não muda a resposta, e não saber a raiz não é "não é nosso".
- **Fica, sem rodar:** a pasta do projeto em `AGENT_STACKS_DIR` (compose e
  `.env`), as redes do compose e as imagens levadas. Nenhuma operação do agente
  apaga a pasta.
- **Dois cliques:** o segundo devolve o mesmo estado, sem pedir de novo.
- **Agente da origem fora do ar:** segue `running`, com o motivo, e a rotina do
  líder insiste até ela voltar. O destino é parado enquanto isso, mas os volumes
  dele ficam.
- **Agente do destino fora do ar:** ver "Nunca as duas cópias", abaixo.
- **Central reiniciada no meio:** o pedido está no banco; sem sinal de vida por
  3 min, a rotina devolve a origem e termina em `cancelled`. Executada em outro
  processo da central, a migração vê o pedido no sinal de vida (até 30 s) ou
  antes de parar a origem e de subir o destino.
- Monitores e alvos de deploy não entram: eles só vão para o destino
  (`TransferSpec.moved`) depois de ele estar no ar, quando já não se cancela.

### Nunca as duas cópias sem aviso

Uma migração só termina com a origem religada quando a central **sabe** que
nenhum container do projeto roda nem vai subir no destino. Com qualquer dúvida ela
segue `running`, com o que falta em `TransferSpec.pending`: **nada encerra por
tempo**, o aviso crítico se repete uma vez por dia e toda pendência tem botão.

| Pendência | O que a central sabe | Origem | O administrador pode |
|---|---|---|---|
| `source_return` | a origem está fora do ar, ou o destino responde mas não está comprovadamente parado | espera parada | tentar agora · religar assim mesmo (termo) · encerrar |
| `target_cleanup` | o agente do destino está fora do ar | no ar | tentar agora · encerrar sem limpar |
| `source_lost` | parte da origem sumiu, e o destino chegou a subir | parada | ficar com o destino · religar o que resta (termo) · encerrar |

**Quando o destino conta como parado.** Duas leituras espaçadas, cada uma com:
nenhum deploy contínuo dele em curso, o agente livre (`ProjectActivity`) e nenhum
container do projeto rodando. Um container rodando sem prova de ser desta migração
não é removido, mas também não deixa a origem voltar. Um agente que reconectou
depois do `up` fica 2 min sob suspeita.

**A prova por container** é o label `com.netmonitor.transfer` com o id da
migração, posto em cada serviço do compose antes do `up`
(`TransferSpec.labelled`). As migrações de antes dele se provam pela pasta da
stack; e sem o registro do `up`, a etapa gravada serve de evidência.

**A trava cobre tudo que cria container do projeto:**

- no agente, `docker/project_turn.rs` dá uma vez por projeto a deploy, compose,
  atualização de imagem e limpeza, todos até o fim mesmo que a central desista.
  `DockerCall::ProjectActivity` (protocolo 13, permissão `read`) diz qual está em
  curso;
- o comando que passa do prazo tem o **grupo de processos** encerrado, e a vez só
  é solta quando a saída dele fecha (o plugin `docker compose` é outro processo);
- a autoatualização espera as vezes acabarem antes de trocar de binário, e o
  binário novo reconhece na partida um comando que o antigo deixou rodando;
- na central, o deploy de um alvo cuja origem ou destino está preso espera na
  fila, com o motivo na tela de Deploys; o da origem guardada falha pedindo para apontar o alvo ao destino.
  Compose e iniciar container são recusados. Durante o "Desfazer" o destino volta
  a ficar preso (`TransferSpec.undoing`).

**Ordem.** Primeiro os containers do destino param, depois a origem volta, e só
então saem os volumes copiados. No "Desfazer", com a origem conferida no ar. Um
`stop` da origem sem resposta não conta como origem de volta até passar o prazo de
parada do container.

**Volume do destino só sai com a origem provada.** Todo `remove-volume` do destino
passa por um ponto só (`runner::remove_target_volumes`), que confere na mesma
tentativa a origem alcançável, com todos os containers e volumes, e rodando. Sem
isso, só os containers saem: os volumes ficam, e o cartão diz o que falta na
origem e que eles podem ser a única cópia.

**"Desfazer" pela metade.** Com o destino já fora do ar (`target_gone`) ou a
central caída no meio (`undoing`), a origem pode ser a única cópia: derrubá-la,
removê-la e "manter as duas" são recusados. A rotina retoma o interrompido quando
os dois servidores respondem, e avisa como crítico enquanto isso.

**Uma ação por migração** também entre os processos da central: uma trava
consultiva por migração (`Coordination::exclusive`).

**Destino morto com a origem guardada.** "Desfazer" precisa dos dois lados;
"Religar a origem" (termo) só da origem, e só com o destino fora do alcance
(agente desconectado ou removido, ou a Engine sem responder). Fica
`target_cleanup`, e quando o servidor volta os containers saem e os **volumes
ficam**: podem ter dados mais novos. Termina `undone`.

**Antes de começar.** Projeto ocupado bloqueia a conferência. Ocupado entre ela e o
começo, a migração espera até 30 min e **confere de novo**. O conflito entre
migrações compara as duas pontas (servidor, projeto e containers), inclusive a
cadeia A → B → C.

**Registro mudado por fora** (um backup restaurado): a execução para, desfaz e
avisa como crítico, em vez de deixar um destino sem dono.

**A pasta no destino** (2026-12-24). Cancelar, falhar ou desfazer também apaga a
pasta que a migração gravou no destino, com o `.env` e as senhas. É a operação
fechada `DockerCall::StackDiscard { project, transfer }`, sob a mesma permissão
que a gravou (`deploy`): o agente não recebe caminho, recusa projeto ocupado ou
com containers, e confere a marca da migração em todos os serviços do compose.
Sai só o que ela gravou (compose, `.env` e temporários); a pasta, só vazia. Roda
por último, com os containers fora e a origem de volta; com os volumes guardados
(a origem não provou que está inteira), ela fica também. Uma recusa não muda o
desfecho: vai ao aviso, com o motivo.

## Ficou para depois

Nada do combinado. Só a `x86_64` rodou na Engine de verdade; as outras
imagens do auxiliar foram conferidas pelo conteúdo (o `rsync`, o BusyBox e o
carregador do musl da arquitetura certa).
