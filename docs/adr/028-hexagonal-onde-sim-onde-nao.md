# ADR 028 — Arquitetura hexagonal: onde sim, onde não

## Status

**Aceito e implementado** (2026-12-02). Todas as memórias de domínio
chaveadas por id do banco migraram para objetos injetados, registrados em
`netmonitor_core::memory::IdKeyedMemories`, com reset avisado entre processos.
Complementa o
[ADR 017](017-arquitetura-modular.md) (fronteiras entre crates) e o
[ADR 018](018-loco-ou-axum.md) (o `AppContext` do Loco fica).

## Contexto

A pergunta foi se o backend ganharia com uma refatoração para arquitetura
hexagonal (portas e adaptadores): o domínio fala só com interfaces, e banco,
HTTP, rede e relógio são adaptadores trocáveis.

Medido no workspace (~275 mil linhas de Rust, ~3.100 testes):

| O que | Medida |
| :--- | :--- |
| Sistemas externos atrás de trait no `core` | Docker (`HostDocker`), equipamento (`DeviceAccess`, `DeviceShell`, `DeviceTransport`), medições (`MonitorChecker`, `Checker`, `HealthSource`), notificação (`NotificationChannel`), eventos (`EventFanout`), liderança (`LeaderLock`), IA (`AiToolHandler`, `Classifier`), rotinas e políticas das áreas |
| Arquivos fora de controller/model que usam `sea_orm` direto | ~290 |
| Arquivos com `AppContext` nos crates | ~185 |
| `repository.rs` dedicados | 5 |
| Declarações `static` com estado ou recurso de processo | 146 |
| Testes `#[serial]` | 612 |
| Leituras diretas de `Utc::now()` | 629, em 261 arquivos |

## Decisão

### Onde **já é** hexagonal — e continua assim

Tudo o que é externo, lento ou perigoso já passa por uma porta do `core` com o
adaptador fornecido pela área (ADR 017). A regra de dependência é verificada
pelo `Cargo.toml` e por `tests/conventions/architecture.rs`, não por
convenção. Nada a refazer.

### Onde **não** vale: repositório por agregado sobre o banco

**Não** se cria uma porta de repositório por agregado com adaptador SeaORM.

1. A porta já existe na prática: os serviços são genéricos em
   `C: ConnectionTrait`, e o SQLite da suíte é o adaptador de teste. Trocar
   SQL real por dublês de repositório **enfraqueceria** a garantia mais cara
   do projeto — a paridade SQLite/PostgreSQL (AGENTS §3, §10-L).
2. O ADR 018 já mediu o equivalente para o `AppContext`: é o mesmo contexto
   com outro nome, nos mesmos ~200 pontos.
3. O sistema está em produção. Seria reescrita de infraestrutura sem efeito
   para o usuário, com o risco concentrado na rede de testes.

### Onde **vale**: estado de processo e relógio

O que a hexagonal resolve de fato aqui é **dependência escondida**: estado em
`static` e relógio lido de dentro da regra. As duas tornam o teste dependente
de ordem (`#[serial]`, ids "únicos" para não colidir, `clear_cache()` à mão)
e fazem "zerar a memória" virar uma lista que cada caminho precisa lembrar.

**Regras, valendo para código novo e para todo módulo que for tocado:**

1. **Estado de domínio do processo é um objeto injetado, não um `static`.**
   Mora no `shared_store`, instalado em `src/initializers/process_deps.rs`
   (`install`) e lido por `from_context` — o mesmo idioma de `Interests`,
   `AgentHub` e `FdbCoordinator`. Clonar compartilha o estado (`Arc`).
2. **Memória chaveada por id do banco implementa `IdKeyedMemory`** (trait
   do `core`, com `reset`) e entra no registro `IdKeyedMemories` pelo ponto
   de montagem (`registries::install_id_keyed_memories`). Todo caminho que
   invalida ids — `Hooks::truncate`, restauração de backup (arquivo e cópia
   guardada) e "apagar todos os itens" — chama **um** método,
   `IdKeyedMemories::invalidate`, sem conhecer área nenhuma: memória nova
   entra pelo registro, não por mais uma chamada em cada caminho (OCP/DIP).
3. **A decisão recebe o instante (`now`) como parâmetro.** `Utc::now()` /
   `Instant::now()` ficam na borda (o controller, a rotina, o método que faz
   E/S). A regra pura — TTL, tolerância, janela de silêncio — é testada com
   instantes construídos, sem `sleep`. Não se cria um trait `Clock` para
   isso: o parâmetro basta e é o que `hysteresis` e `silence` já faziam.
4. **Decisão pura separada da busca.** A função que decide recebe os dados já
   carregados; uma função fina busca e grava (como `baseline::compute_*` e
   `calculate_*`, `state_machine`, `evaluator`).

Não se faz campanha sobre o resto: os `static` legítimos (tabela abaixo)
ficam, e as leituras de relógio mudam quando o módulo for tocado.

## Implementação

### O contrato (`crates/core/src/memory.rs`)

- `IdKeyedMemory` — `name()` e `reset()`: esquece tudo **neste processo**.
- `IdKeyedMemories` — o registro no `shared_store`. `invalidate()` zera todas
  as memórias daqui e anuncia `Notice::MemoryReset` pelo barramento.
- **Entre processos** (ADR 025): no PostgreSQL o aviso sai por
  `LISTEN`/`NOTIFY`; quem recebe (`fanout::receive::deliver`) chama
  `EventBus::apply_remote_memory_reset`, que zera só a memória local, **sem
  reavisar** — dois processos não trocam resets para sempre, e o próprio
  aviso que volta pelo `LISTEN` é ignorado pela origem. No SQLite (um
  processo só) o aviso não tem para quem ir.
- O barramento guarda só o conjunto local (sem o barramento dentro): não há
  ciclo de `Arc` entre os dois.

### As memórias migradas

| Memória | Crate | Antes | Risco que o reset fecha |
| :--- | :--- | :--- | :--- |
| `AlertMemory` (`ToleranceTracker` + `BaselineCache`) | `nucleo` | 2 `static` | Contagem de tolerância e baseline do alvo de antes valendo para a regra/monitor novo de mesmo id. |
| `MacLearnCooldown` | `nucleo` | `static` | Dispositivo restaurado esperando o cooldown do de antes para aprender o MAC. |
| `DeviceCadence` | `core` | `static` + `AtomicI64` | Coleta SNMP do dispositivo novo adiada pela reserva do de antes. |
| `FdbCoordinator` (só o cooldown) | `network` | já era objeto; não era zerado na restauração | Cooldown de coleta FDB herdado. O conjunto em voo **não** é zerado: protege a coleta em curso e se esvazia sozinho. |
| `TrafficMemory` | `vpn` | 2 `static` | Taxa em bps calculada pelo delta entre contadores de peers diferentes de mesmo id (pico falso). |
| `RoamingMemory` (posição, ping-pong e a trava da rodada) | `network-wifi` | 3 `static` | Troca de AP falsa: a posição guarda o id do AP; o ping-pong é recarregado do banco. |

**Defeitos corrigidos no caminho:** a restauração de backup e o "apagar
todos os itens" limpavam só a baseline — esqueciam a tolerância dos alertas
e não alcançavam nenhuma memória das áreas nem os outros processos.

**Outras correções do mesmo trabalho:**

- `alerts::silence::window_open`: a regra "o prazo do silêncio não venceu",
  repetida em três pontos, mora num lugar só.
- A validade do `BaselineCache` e do `MacLearnCooldown` recebe o `Instant` de
  quem chama: TTL e despejo testados sem esperar.
- Testes: cada contexto nasce com as suas memórias. Saíram os ids "únicos"
  (900_10x), 13 `clear_cache()`, o `roaming::forget()` e `#[serial]` que só
  existiam por causa dos `static`. `tests/requests/process_deps.rs` prova que o
  processo de `task` (o scheduler) registra todas as memórias, e
  `tests/requests/settings.rs` prova pela API que "apagar todos os itens"
  as esquece.

## Inventário dos `static` (2026-12-02)

| Classe | Qtde. | O que fazer |
| :--- | :-: | :--- |
| Regex compilada uma vez | 42 | Fica. |
| Cliente HTTP reaproveitado (AGENTS §11) | 21 | Fica. |
| Catálogo/registro imutável e configuração lida uma vez (widgets, ferramentas da IA, adapters, geradores de perfil VPN, chave de cifra, proxies confiáveis) | ~20 | Fica. |
| Guarda de concorrência de recurso do processo (conjuntos "em andamento", travas, semáforos, tokens de cancelamento, rate limiters) | ~30 | Fica: protege recurso local. |
| Cache de recurso externo, não chaveado por id do banco (motor SNMP, chaves mestras, AST de plugin, cliente Docker, registro OUI) | ~12 | Fica. |
| Cofre de segredo efêmero (chave de peer, credencial de plugin, matrícula de agente) | 3 | Fica: é decisão de segurança (AGENTS §7). |
| Cadência das rotinas por **nome** (`routines::cadence::is_due`) | 1 | Fica: a chave é o nome fixo da rotina, não um id do banco. |
| Aviso de log na transição por **interface** (`vpn::peer_status`, `WARNED`) | 1 | Fica: chave é o nome da interface (`wg0`), e o estado só evita repetir um log. Reclassificado — não é estado de domínio. |
| **Estado de domínio chaveado por id do banco** | 10 | **Migrado** (tabela acima). Novo entra como `IdKeyedMemory`. |

## Consequências

- Novo estado de domínio em `static` é recusado na revisão (AGENTS §10).
- Memória nova chaveada por id implementa `IdKeyedMemory` e entra em
  `registries::install_id_keyed_memories`; quem invalida ids não muda.
- `Notice` ganhou `MemoryReset`. Um processo de versão anterior descarta o
  aviso como ilegível (o ouvinte já trata assim), sem derrubar a escuta.
- O `#[serial]` dos testes continua onde protege outro estado global (rate
  limiter, variáveis de ambiente); estas memórias deixaram de ser um dos
  motivos.
