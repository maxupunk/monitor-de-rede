# ADR 011 — Agente remoto por canal de saída sobre a VPN

## Status

Aceito em 2026-09-22. Implementado em seis fases (F0–F6, ver `roadmap.md`):
canal e enrollment, Docker remoto, telemetria e histórico, absorção do probe,
pull/update/compose e provisionamento pela VPN. Desde o
[ADR 014](014-docker-local-pelo-agente.md) o Docker da própria central também
é atendido por um agente (o local), e o host `local` deixou de existir.

Validação ponta a ponta feita com a central em PostgreSQL e o agente em
container (imagem `--target agent`) contra o Docker Desktop: enrollment,
reconexão com o token salvo, ciclo de vida remoto com auditoria `agent-<id>/…`,
recusa de ação sobre o próprio container, recreate com troca real de imagem e
preservação de ambiente e labels, snapshots ao vivo e rollups no histórico.

## Contexto

O NetMonitor enxerga só a Docker Engine do próprio host (ADR 010). Os
servidores de clientes já se ligam à central pela VPN WireGuard (seção 10 de
`arquitetura.md`), e o objetivo é, a partir da central:

- ver o que roda no Docker de cada servidor e gerenciar seus containers
  (ciclo de vida, pull/update e compose);
- coletar métricas de host e de containers para análise histórica;
- executar monitores e discovery a partir do site remoto, papel que hoje é do
  probe (`backend-cli task probe_run`).

O probe atual não serve de base para isso sem mudanças:

- faz short-polling HTTP a cada 5 s e não tem canal de comando da central para
  o agente;
- não transmite streams (logs em follow, progresso de pull);
- sobe um Loco completo só para reaproveitar `run_monitor`.

Quem fala com `docker.sock` tem root no host. Isso vale para o agente em cada
servidor remoto.

## Decisão

- **Um agente só**, evolução do probe: continua sendo uma linha de `probes`,
  agora com capacidades (Docker, métricas de host, monitores, discovery).
- **Canal de saída.** O agente abre um WebSocket persistente para a central,
  pelo IP dela no túnel. O agente **não escuta porta nenhuma**. A central nunca
  chama o agente, porque uma porta em cada host com poder de `docker.sock`
  seria exatamente o alvo a proteger. O WireGuard já cifra e autentica o
  transporte.
- **Protocolo tipado com correlação.** Os envelopes carregam `id` (UUID),
  request/response, stream e evento, com prazo em todo request. Os comandos
  Docker formam um enum fechado. **Não existe proxy genérico** para a API da
  Engine.
- **A central interpreta, o agente só busca.** A camada Docker se divide em:
  - `services/docker/source.rs`: o trait `DockerEngine`, com os métodos crus
    que devolvem o JSON da Engine;
  - `services/docker/engine.rs`: mapeamento, redação de segredos e regras.

  O host local usa `LocalEngine`, o `bollard` pelo socket. Um servidor remoto
  usa uma fonte que faz RPC pelo canal, e do lado de lá o agente executa o
  **mesmo** `LocalEngine`. A redação de ambiente e labels continua num único
  lugar.
- **Checks sem `AppContext`.** `run_monitor_with` e `scan_network_with`
  recebem `CheckDeps`, que hoje contém só o cliente ICMP. O agente é um binário
  que não sobe o Loco nem abre banco e reaproveita os mesmos checkers.
- **A política local do agente é soberana.** A lista de ações permitidas
  (`read`, `lifecycle`, `update`, `compose`, `monitor`, `discovery`) é
  configurada no servidor remoto e anunciada à central. A central não
  consegue ampliá-la, então comprometer a central não entrega update/compose
  em hosts que não os liberaram.
- **Token único por agente**, obtido por um código de enrollment de uso único
  e com validade curta. O `DEFAULT_VPN_PROBE_TOKEN` segue exclusivo do
  `vpn-probe`. Quando o agente está vinculado a um dispositivo VPN, a conexão
  precisa vir do IP daquele túnel.
  O instalador nunca apaga o token salvo: quem troca um código novo é o agente,
  e o token só é substituído se a central aceitar (`<state>/enroll-spent` guarda
  o hash do código já usado). Rodar o mesmo comando duas vezes é inofensivo.
- **O CLI `docker compose` só roda no agente**, no host remoto. O processo da
  API continua sem executar `docker` (ADR 010 e AGENTS §7).
- **O tempo real segue a regra do SSE.** O navegador continua recebendo tudo
  pelo stream global. A central só pede snapshots ao vivo aos agentes enquanto
  há assinantes. As métricas históricas chegam em rollups de 1 minuto,
  agregados no agente, com buffer offline.

## Consequências

- A camada Docker passa a ter uma fonte injetável, e os testes cobrem
  mapeamento e regras com uma fonte falsa, sem Engine real.
- O agente é um segundo binário do mesmo crate. Ele não duplica código, mas
  herda o tamanho do link. Extrair crates é otimização futura.
- O host remoto confia no agente como confia em qualquer software com acesso
  ao `docker.sock`. A mitigação é não abrir porta, manter a política local, o
  vínculo com o IP do túnel e a auditoria de toda mutação.
- Compose em modo container exige os diretórios dos projetos montados no mesmo
  caminho. Sem isso a ação falha com a mensagem do próprio CLI (que chega à
  tela pelo evento da operação), e o caminho recomendado é o binário via
  systemd.
- Os endpoints de polling do probe (`/api/probes/heartbeat|tasks|results`),
  `probe_run`, o registrador e o fallback local do agendador **permanecem**
  (AGENTS §6).

## Adendo (2026-11-16) — o caminho é escolhido ao conectar

O agente continua com **um** endereço da central (`AGENT_SERVER_URL`) e não
troca de caminho sozinho. Uma lista de endereços com retorno automático ao
domínio foi descartada: com o vínculo ao IP do túnel a central recusaria a
conexão de fora, e sem o vínculo um token vazado voltaria a valer pela
internet — exatamente o que o túnel fecha.

O que mudou é a tela: "Conectar servidor" pergunta por onde o servidor alcança
a central, e cada área declara os seus caminhos (`serverConnectPaths`, ADR
017). O núcleo traz os diretos (rede local e internet/HTTPS, que só escolhem o
tipo de endereço do comando de instalação); a VPN traz o dela, com fluxo
próprio — o assistente de peer no perfil Linux e o script que sobe o túnel e
instala o agente. O WireGuard chega pelo IP público da central, então o
caminho serve também quando o domínio só atende HTTPS por um proxy.

Um servidor já conectado entra no túnel sem virar outro cadastro:
`POST /api/vpn/peers` aceita `agentId`, o peer novo recebe aquele agente
(`registration::attach_to_device`) e ele passa a exigir o IP do túnel. Agente
local, revogado ou já vinculado a um dispositivo é recusado antes de o peer
ser criado.

## Adendo (2026-11-16) — a tela escolhe as permissões da instalação

O comando de instalação (e o script da VPN) passa a levar `AGENT_ALLOW` e
`AGENT_DATABASE_TARGETS` escolhidos na tela. A sugestão marca **tudo**, com a
ponte de banco apontando para as redes do Docker, porque o uso comum é
gerenciar e fazer backup dos containers do próprio host; o operador desmarca o
que não quer antes de colar o comando. A política continua do host: o padrão
do binário sem `AGENT_ALLOW` segue conservador, e a central não a amplia
depois de instalada — o que mudou é só o texto que o operador vê e cola. A
escolha do agente da VPN fica em `probes.configuration.installPolicy`, para o
script regerado na rotação de chaves sair igual (`core::agents::install_policy`).

## Adendo (2026-09-30) — `Command::DeviceIo`

Os plugins de dispositivo ([ADR 012](012-plugins-de-dispositivo.md)) alcançam
equipamentos da rede de um site pelo agente dele. O desenho acima continua
valendo:

- o agente recebe só **operações unitárias** (`SshExec`, `HttpRequest`,
  `TelnetExec`), nunca o script — o enum segue fechado e sem interpretador;
- permissão nova `device_io`, **fora** do padrão do `AGENT_ALLOW`: o admin do
  host precisa liberá-la;
- o agente só aceita alvo em rede privada/CGNAT/link-local, e
  `AGENT_DEVICE_CIDRS` (opcional) restringe mais;
- a credencial viaja no pedido, pelo WSS já autenticado, e não é gravada no
  agente.

## Adendo (2026-10-08) — ponte de banco (`Command::DatabaseTunnel`)

O backup de bancos que só a rede de um site alcança passa pelo agente dele
([ADR 013](013-ponte-de-banco-pelo-agente.md)). O "nenhum proxy genérico"
continua valendo — a ponte é um comando fechado, como o `device_io` é por
operação:

- o agente só **copia bytes** até um `host:porta` — não fala SQL, não recebe
  dump nem script; o dump continua na central;
- permissão nova `database`, **fora** do padrão do `AGENT_ALLOW`;
- lista local **obrigatória** `AGENT_DATABASE_TARGETS` (vazia recusa tudo), só
  rede privada/CGNAT/link-local; a central não a amplia;
- vida curta (só durante um backup ou restauração), no máximo 2 pontes por
  agente, e o canal de controle passa na frente dos dados;
- os dados vão em quadros **binários** com janela de crédito e zstd
  adaptativo; continua sem nenhuma porta aberta no agente;
- o protocolo passou para a **versão 2**, e o handshake recusa versão
  diferente: central e agente sobem juntos.

## Adendo (2026-10-16) — teste de vazão (`Command::Throughput`) e protocolo 4

O teste de enlace ([ADR 015](015-teste-de-enlace.md), §6) pode partir do
agente de um site. O desenho continua o mesmo — comando fechado, política local
soberana, nenhuma porta aberta no agente:

- `Command::Throughput { target, port, spec, auth }`: o agente **só dirige**
  (cliente iperf3/btest nativo, o mesmo `LocalDriver` da central) até
  `target:port`; nunca serve um teste nem abre porta. Cada amostra de 1 s vai
  num `Chunk`; o `Response` leva o relatório; `Cancel` interrompe e o servidor
  do outro lado é avisado;
- permissão nova `throughput`, **fora** do padrão do `AGENT_ALLOW` (medir
  satura o enlace);
- alvo só em rede privada/CGNAT/link-local e, quando houver,
  `AGENT_DEVICE_CIDRS` — checado nos dois lados, e a decisão é do agente;
- um teste por agente de cada vez (o segundo recebe `Conflict`);
- a credencial do btest, quando houver, viaja no pedido e o `Debug` não a
  mostra;
- `Command::DeviceIo` passa a mandar cada linha da saída em `Chunk` enquanto o
  comando roda (`device.ssh_live`); a resposta final continua a completa;
- o protocolo passou para a **versão 4**.

Permissões do `AGENT_ALLOW`, para referência:

| Permissão | Padrão | Libera |
|---|---|---|
| `read` | sim (sempre) | inventário, inspeção, logs e métricas Docker |
| `lifecycle` | sim | start/stop/restart/remove, redes, volumes, imagens |
| `monitor` | sim | monitores da central executados do site |
| `discovery` | sim | varredura de rede do site |
| `update` | não | pull de imagem e recriação de container |
| `compose` | não | ações de projeto compose (CLI no host) |
| `device_io` | não | SSH/HTTP/Telnet de plugins até equipamentos do site |
| `database` | não | ponte TCP de backup de banco (ADR 013) |
| `volume_export` | não | exportar o conteúdo de um volume (ADR 014) |
| `throughput` | não | dirigir teste de vazão até equipamento do site (ADR 015) |
| `migrate` | não | mover projeto entre servidores: entregar imagem local e gravar volume recebido (ADR 026) |

## Adendo (2026-12-23) — entrega confirmada e protocolo 13

O buffer offline dava por entregue o que tinha escrito no socket. Uma queda da
conexão perdia o que ainda estava nas filas e no TCP — cerca de 130 eventos.

**Decisão.** O agente só descarta o que a central confirma ter gravado:

- `Body::Delivery { seq, event }` (agente → central) leva rollups e os
  resultados de monitor e de varredura. Estes dois só vão por aí: o agente os põe
  no buffer antes de responder, e o `Response` do pedido vira um aviso de fim
  (`null`) — senão uma varredura de horas se perderia com o que está nas filas. O `id` do envelope é a identidade do evento: nasce com ele, vai ao
  disco e é a mesma em todo reenvio. `seq` só ordena dentro da conexão.
  `Body::Event` fica para os snapshots ao vivo, que o próximo substitui;
- `Body::DeliveryAck { seq }` (central → agente) é cumulativo — tudo até `seq` —
  e sai por lote (até 16 entregas, ou quando a fila esvazia), depois do commit;
- no máximo 32 eventos ou 512 KiB em voo. É metade da fila de saída do agente:
  esvaziar o buffer nunca ocupa a vaga das respostas nem segura uma ponte;
- o buffer guarda até `AGENT_OUTBOX_MAX` eventos (10 000) e 64 MiB. Acima disso
  saem os mais antigos, com aviso e total no log do agente. Um evento que não
  cabe num quadro é recusado na entrada, senão prenderia a fila;
- o arquivo é `deliveries.jsonl`, uma linha por evento: guardar acrescenta uma
  linha, e ele é refeito quando as confirmações acumulam (até 4 MiB de sobra). A
  gravação não copia a fila em memória. O arquivo refeito passa por `fsync` antes
  da troca; a linha acrescentada, não: uma queda de energia pode perder os últimos
  eventos, nunca o arquivo. O que não puder ser lido fica em `deliveries.ilegivel`.

**Falha ao gravar.** A ordem é sagrada, porque a confirmação é cumulativa: o
evento que falhou segura os seguintes. A central só desiste dele quando o banco
recusa o **conteúdo** (SQLSTATE das classes 22 e 23 e os equivalentes do SQLite),
depois de 3 tentativas; a varredura descartada assim termina como falha, com o
motivo. Os NUL dos textos, que o PostgreSQL não guarda, saem antes. Qualquer outra falha — banco fora, disco cheio, só
leitura — espera sem limite, com aviso no log. Alvo apagado ou de outro agente é
recusa definitiva e confirma na hora. O que vem depois do commit de um resultado
(status do dispositivo, alertas, tempo real) é melhor esforço: um erro ali não
volta, senão a repetição acharia a linha pronta e pularia o resto.

**Repetição.** São dois níveis, sem tabela nova:

| Onde | Chave | Cobre |
|---|---|---|
| Memória do processo (`DeliveryLedger`, 2 048 por agente) | `id` da entrega | queda entre gravar e confirmar; conexão nova com a antiga ainda gravando |
| `host_metrics_1m` / `container_metrics_1m` | `(host, [container,] minuto)`, upsert | reinício da central |
| `monitor_results` | `(monitor, início, fim)`, conferida na transação | reinício da central; a repetição não reavalia alerta |
| `discovery_runs` | a execução, por UPDATE condicional ao estado: falha não sobrescreve o que terminou, resultado atrasado substitui falha | reinício da central |

**O que resta.** Uma duplicata exige duas coisas juntas, e só alcança os até 32
eventos em voo: a central reiniciar entre gravar e confirmar e o relógio do agente
estar adiantado (mais de 5 minutos nos rollups, mais de 2 segundos além da
chegada nos resultados). Só então a central troca o horário pelo seu, e a chave
muda no reenvio. Se a central cair entre gravar um resultado e avaliar os
alertas dele, a repetição não os avalia: quem o faz é o próximo resultado.

**Versão.** `PROTOCOL_VERSION` sobe para **13**. O agente no 12 é recusado com
`Close` 4426 e se atualiza pela central ([ADR 031](031-autoatualizacao-do-agente.md));
a versão nova traz os eventos do `outbox.json` dele para o arquivo dela e só
apaga o antigo depois de 60 s de pé. Se ela não se firmar e o 12 voltar, ele
encontra o arquivo como deixou, e o que a nova guardou espera no arquivo dela.
