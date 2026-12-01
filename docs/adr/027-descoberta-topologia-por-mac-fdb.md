# ADR 027 — Descoberta de topologia por tabela MAC (FDB/bridge)

## Status

**Aceito** (2026-12-01) **e implementado**. Estende a área Rede (`netmonitor-network`), o coletor SNMP (ADR 001), o acesso via `DeviceTransport` (ADR 011, ADR 012, ADR 016) e o esquema PostgreSQL/SQLite (ADR 020). Não atravessa nenhuma fronteira do AGENTS §7 nem altera o `PROTOCOL_VERSION` do agente remoto.

## Contexto

Até aqui, a topologia física do NetMonitor dependia de três fontes:

1. **LLDP / CDP** (confiança 95 / 90): preciso quando ambos os equipamentos anunciam LLDP/CDP por SNMP, mas ausente em switches de baixo custo, roteadores OpenWrt sem `lldpd`, impressoras, câmeras, servidores e dispositivos finais;
2. **Inferência por sub-rede** (`subnet_inference`, confiança 60): liga cada host não-infraestrutura ao roteador principal da rede **sem saber a porta física** nem se há switches ou APs intermediários no caminho;
3. **Enlaces manuais** (`user_defined`, confiança 100): exigem manutenção humana a cada troca de cabo ou porta.

Na prática (inclusive no parque real de produção: borda OpenWrt, APs OpenWrt e switches/roteadores MikroTik), todo equipamento com bridge ou switch gerenciável já conhece **em qual porta física cada endereço MAC foi aprendido** (tabela FDB / bridge forwarding database) — mesmo quando os dispositivos conectados não falam LLDP nem SNMP.

## Decisão

### 1. Contrato único e adapters plugáveis (OCP / SOLID)

Toda fonte de tabela FDB entrega o mesmo modelo normalizado (`topology::fdb::FdbObservation`):

- `source_device_id`: equipamento que observou o MAC;
- `mac_address`: MAC unicast normalizado (`aa:bb:cc:dd:ee:ff`), descartando zerado (`00:00:00:00:00:00`), broadcast (`ff:ff:ff:ff:ff:ff`) e multicast (bit I/G `0x01`);
- `port` (`FdbPortRef`): `interface_id`, `interface_name`, `if_index` e/ou `bridge_port`;
- `vlan_id`: opcional (`1..=4094`);
- `source_kind`: `snmp_bridge`, `snmp_qbridge`, `openwrt_ssh` ou `mikrotik_ssh`;
- `observed_at`: instante UTC da coleta.

Cada fonte implementa o trait `FdbCollectorAdapter` e é registrada em `FdbCollectorRegistry` (aberto para extensão, fechado para modificação):

| Adapter | Mecanismo | Detalhes |
|---|---|---|
| `SnmpFdbAdapter` (`snmp_adapter.rs` + `snmp/collectors.rs`) | SNMP `BRIDGE-MIB` (`1.3.6.1.2.1.17.4.3.1`), `Q-BRIDGE-MIB` (`1.3.6.1.2.1.17.7.1.2.2.1`), `dot1qVlanFdbId` (`1.3.6.1.2.1.17.7.1.4.2.1.3`) e `dot1dBasePortIfIndex` (`1.3.6.1.2.1.17.1.4.1.2`) | Parsers puros sem UDP; filtra `status` `invalid(2)`, `self(4)` e `mgmt(5)` e porta `0`; converte `dot1qFdbId` → `vlan_id` apenas via mapa 1-para-1 de `dot1qVlanFdbId` (nunca grava `fdbId` bruto como VLAN); dá precedência à `Q-BRIDGE-MIB` sobre `BRIDGE-MIB`; retorna `Err` apenas quando **ambas** as tabelas FDB (`dot1d` e `dot1q`) falham, tratando `Ok(vazio)` como retrato válido que limpa linhas `snmp_bridge`/`snmp_qbridge` antigas (após avaliar fallback SSH dedicado, sem tocar em linhas SSH). **Fora** de `scan_with_profiles` e do tempo medido do monitor SNMP — roda em segundo plano no servidor/scheduler contínuo sob cooldown de 5 min. |
| `OpenwrtSshFdbAdapter` (`openwrt_adapter.rs`) | SSH somente-leitura via `DeviceTransport` | Executa em uma chamada POSIX `/sys/class/net/*/brif/*`, `bridge fdb show`, fallback `brctl showmacs` (BusyBox) e `iwinfo <iface> assoclist`. Filtra entradas `permanent`/`local`/`self` e masters de bridge (`br-lan`), exclui toda bridge de container (`docker*`, `virbr*`, `cni*`, `flannel*`, `podman*`, `br-<8+ hex>` do Docker e qualquer bridge cujos membros em `brif/*` sejam exclusivamente `veth*`) e descarta qualquer observação em porta `veth*`/container. Filtro estrito de alvo: só aceita OpenWrt (`openwrt` no OS/firmware/vendor), Linux explicitamente de infraestrutura (`router`, `switch`, `access_point`, `ap`, `firewall`) ou Linux com interface de bridge real cadastrada (`br-*` não-Docker / `if_type == "bridge"` não-container) — servidores Linux comuns (inclusive hosts Docker com `docker0`/`br-<hex>`/`veth*`) não são consultados automaticamente. |
| `MikrotikSshFdbAdapter` (`mikrotik_adapter.rs`) | SSH somente-leitura via `DeviceTransport` | Executa `/interface bridge host print terse without-paging` (compatível com RouterOS 6 `interface=` e RouterOS 7 `on-interface=`, com fallback tabular). Filtra flags `L`/`X`/`I`, `local=yes`/`disabled=yes`/`invalid=yes` e entradas na própria interface `bridge`. |

### 2. Decisão sobre o agente remoto (`netmonitor-agent`)

Avaliou-se criar um novo comando no `agent-protocol` (ex.: `Command::BridgeFdb`) para ler FDB local do host onde o `netmonitor-agent` roda. **Decidiu-se NÃO alterar o protocolo nem subir `PROTOCOL_VERSION` (mantido em 9)** por três razões concretas:

1. **Coleta remota já funciona hoje pelo transporte existente**: os adapters SSH (`OpenwrtSshFdbAdapter` e `MikrotikSshFdbAdapter`) usam `DeviceTransport` (`LocalTransport` na central ou `AgentTransport` via `Command::DeviceIo` quando a credencial do equipamento define `via_probe_id`). Assim, equipamentos OpenWrt, MikroTik e hosts Linux com bridge em sites remotos já são coletados através do `netmonitor-agent` respeitando integralmente `AGENT_ALLOW=device_io` e `AGENT_DEVICE_CIDRS`, com zero quebra de agentes em produção.
2. **Descoberta de MACs remotos já passa pelo agente**: `Command::Discovery` (permissão `discovery`) já coleta ARP/MACs em sites remotos e grava em `discovery_results`, que alimenta o diretório `FdbMacDirectory`.
3. **Handshake estrito (AGENTS §7 / ADR 013)**: subir `PROTOCOL_VERSION` de 9 para 10 desconectaria imediatamente todos os agentes v9 em produção sem ganho prático para hosts Docker (que raramente atuam como switch L2 físico). Caso um futuro caso de uso exija leitura direta da bridge local de um host Linux com agente sem SSH/SNMP, basta adicionar um novo `impl FdbCollectorAdapter` e, no próximo bump planejado de protocolo, um `Command::BridgeFdb` fechado sob `Permission::Discovery`.

### 3. Persistência em `device_fdb_entries`, coordenação em segundo plano e retenção (PostgreSQL + SQLite)

Nova migration `m20261201_000001_device_fdb_entries` no crate `netmonitor-network` (registrada no fim de `netmonitor_network::migrations::migrations()` e em `netmonitor_core::models::tables::CREATION_ORDER`).

- Permite cruzar observações colhidas em momentos diferentes (ex.: poll SNMP do MikroTik às T+0 e coleta SSH do OpenWrt às T+30s) dentro da janela `FDB_MAX_AGE` (24 horas).
- **Retrato único e sem bloat/WAL**: `replace_device_observations` compara o conjunto normalizado novo com o persistido antes de escrever — pula `DELETE`+`INSERT` quando o retrato não mudou (renovando apenas `observed_at` a cada 6 h para evitar expiração de entradas estáveis) e, quando grava um novo retrato não-vazio, limpa todas as fontes anteriores daquele `device_id` para impedir coexistência de SNMP e SSH dividindo `mac_count`.
- **Coleta assíncrona no servidor, garantia síncrona em CLI de vida curta, semáforo e cooldown (`topology/fdb/coordinator.rs`)**:
  - `FdbCoordinator` (instalado em `AppContext.shared_store` por `process_deps::install`) mantém o flag explícito `background_worker_active: AtomicBool` (iniciado como `false`) e o método `flush(&ctx)`. Somente processos de longa duração (servidor HTTP em `MonitoringInitializer::before_run` e `task scheduler_loop` via `cycle.detached`) ligam o worker em segundo plano (`start_background_worker`);
  - Em processos de longa duração (`background_worker_active == true`), `schedule_device_fdb_collection` agenda a coleta FDB (SNMP + fallback SSH dedicado) em segundo plano com dedup por dispositivo e `Semaphore` (máx. 4 simultâneas), mantendo o walk FDB e o SSH completamente fora de `scan_with_profiles` e da latência medida dos monitores SNMP;
  - Em processos de vida curta (`background_worker_active == false`, ex.: `backend-cli task scheduler_run`), `schedule_device_fdb_collection` aguarda a coleta FDB e drena a resolução via `FdbCoordinator::flush(ctx)` antes de retornar, garantindo que nenhum trabalho seja perdido quando o processo de CLI encerra;
  - Não existe caminho paralelo sem cooldown/semáforo (toda coleta automática passa por `FdbCoordinator`);
  - `FdbAttemptCooldown` registra toda **tentativa** por `(device_id, source_kind)` — sucesso, retorno vazio ou erro — aplicando cooldown de 5 minutos tanto ao SNMP FDB quanto ao fallback SSH;
  - Equipamentos **sem SNMP** (`snmp_enabled = false`) com acesso dedicado SSH (OpenWrt / RouterOS / Linux bridge) são coletados pela rotina `SshFdbCollection` (`coleta_fdb_ssh`, `Area::Network`, em `crates/network/src/routines.rs`), respeitando a pausa da área e o mesmo cooldown de tentativas.
- **Worker com debounce, retentativa com backoff exponencial e serialização contra duplicatas**:
  - Os coletores apenas sinalizam `FdbCoordinator::request_resolve`, cujo worker único em segundo plano agrupa rajadas de polls próximos (`debounce = 2 s`) numa única resolução global;
  - Quando a resolução global em segundo plano retorna `Err`, o worker **remarca `dirty = true`**, aguarda backoff exponencial (`DEFAULT_INITIAL_RETRY_BACKOFF = 5 s`, dobrando a cada falha consecutiva até `MAX_RETRY_BACKOFF = 5 min`) e retenta automaticamente mesmo sem novos eventos na rede; o primeiro `Ok` reseta o backoff para o valor inicial;
  - Toda resolução/persistência de enlaces (`resolve_and_persist_fdb_links`, `infer_subnet_links` / `POST /api/topology/recalculate` e `persist_resolved_links_detailed`) é serializada intra-processo via `tokio::sync::Mutex` e entre processos no PostgreSQL via `pg_advisory_xact_lock` dentro de `begin_write` (no-op em SQLite, onde `BEGIN IMMEDIATE` já serializa).
- **Retenção automática**: `FdbEntriesRetention` (`tabela_mac_fdb`, `RetentionJob` de `Area::Network` montado em `backend/src/registries.rs`) remove periodicamente linhas de `device_fdb_entries` com `observed_at < now - FDB_MAX_AGE` (24 h).
- Tipos compatíveis 1:1 com PostgreSQL 18 e SQLite (`big_integer` → `i64`, `integer_null` → `Option<i32>`).

### 4. Resolvedor único: porta de borda vs tronco/uplink (`topology/fdb/resolver.rs`)

Função pura (`resolve_fdb_topology`) que cruza:

- **Diretório MAC → dispositivo (`FdbMacDirectory`)**: prioridade 1 para `device_interfaces.mac_address` (autoritativo, inclusive identificando `target_interface_id` quando o MAC pertence a uma única interface física de menor tier no destino); prioridade 2 para pares `(ip, mac)` da última varredura concluída (`discovery_results`) casados por IP único do dispositivo. MAC compartilhado por múltiplos dispositivos é ignorado para evitar enlaces falsos.
- **Mapeamento estrito de porta**: resolve `interface_id` apenas por `interface_id`, `if_index` ou `interface_name` (`name`/`alias`/`description`). Nunca mapeia `bridge_port` (`dot1dBasePort`) contra `snmp_index` (`ifIndex`): sem `if_index` nem nome, `interface_id` permanece `None` (mantendo apenas `PortKey::BridgePort`).
- **Filtro de higiene e portas virtuais**: descarta self-MACs do próprio equipamento observador, multicast/broadcast e entradas em bridge master (`br-lan`, `bridge1`, `if_type == "bridge"`) sempre que o equipamento também observou aquele MAC numa porta membro física (`lan1`, `ether2`, `sfp1`, `phy0-ap0`).
- **Contagem real por porta**: conta *todos* os MACs unicast observados em cada `(equipamento, porta)` — incluindo clientes não cadastrados — para medir com precisão quais portas são troncos/uplinks e quais são portas de borda.
- **Fase A — Enlaces diretos bridge↔bridge / roteador↔AP (condição AFT tolerante + ordenação por força de evidência)**:
  - Avalia `(macs(A:pA) ∩ macs(B:pB)) \ (own_macs(A) ∪ own_macs(B))`, fora os MACs virtuais de redundância de gateway (VRRP `00:00:5e:00:01/02:xx`, HSRP `00:00:0c:07:ac:xx`): o par só é enlace direto com interseção vazia. O horário das observações não desempata (um retrato sem mudança guarda o horário antigo); na dúvida, o par sai da Fase A e o alvo é ligado pela Fase B, que perde detalhe mas não inventa enlace;
  - Coleta todos os candidatos válidos da Fase A e os ordena por força de evidência — `(contemporary_overlap, total_overlap, port_tier_a + port_tier_b, interfaces_nao_resolvidas, mac_count_a + mac_count_b, a, b)` — antes do Union-Find (`components.connected(a, b)` / `union`), garantindo que enlaces com interseção limpa e portas físicas resolvidas vençam candidatos mais fracos independentemente da ordem numérica de IDs, emitindo o enlace físico direto `(A:pA ↔ B:pB)` com **ambas as portas** preenchidas.
- **Fase B — Enlaces de borda e unidirecionais**: indexa as observações por `target_device_id` uma única vez (`O(S log S)`) e escolhe a porta de borda real antes de tronco/camada pela chave lexicográfica:
  `(is_transit_port, is_interbridge_port, port_mac_count > 1, port_tier, port_mac_count, interface_id.is_none(), source_device_id, port_key)`.
  Portas sem fio (`ieee80211`, `wlan*`, `phy*-ap*`) geram `link_type = "wireless"`; demais geram `link_type = "ethernet"`.

### 5. Integração com `link_resolver`, poda, `edge_state`, `inference` e SSE

- `discovery_method = "mac_fdb"`, `confidence = 80`:
  - **Substitui** `subnet_inference` (60) automaticamente (tanto no mesmo par via `plan_upsert` quanto podando enlaces `subnet_inference` não confirmados que apontavam para o roteador quando o FDB descobre que o host está em um switch, AP ou bridge);
  - **Poda sem flapping (`FDB_ABSENCE_GRACE = 1 h`) e reatribuição de observador expirado**: na mesma transação, enlaces `mac_fdb` não confirmados que saíram de `resolved_pairs` só são podados em dois casos:
    1. **Superado** (poda imediata, mesmo dentro da carência de 1 h e mesmo quando a origem antiga está fora de `fresh_observers`, ex.: observador expirado > 24 h cujo host foi reatribuído pela Fase B a um observador fresco): quando as duas pontas já pertencem ao mesmo componente conexo dos enlaces resolvidos, ou quando o destino folha (`!fresh_observers && !resolved_sources`) foi ligado a outra origem nesta rodada, ou quando a mesma porta física de destino (`target_interface_id`) passou a apontar para outro vizinho — preservando sempre cadeias válidas de backbone switch↔switch;
    2. **Ausente após carência**: não superado, pelo menos uma ponta em `fresh_observers`, **e** `last_seen_at` vencido (`None` ou `now - last_seen_at > FDB_ABSENCE_GRACE`), evitando que o envelhecimento natural de tabelas FDB (~300 s em hosts ociosos) remova e recrie enlaces em ciclo (flapping).
  - **Preserva porta conhecida no mesmo método**: em `link_resolver::plan_upsert`, sobrescritas do mesmo método automático (`mac_fdb` → `mac_fdb`, `lldp` → `lldp`, não confirmado) preservam a porta já gravada quando o novo enlace traz `None` naquela ponta, evitando flapping;
  - **Nunca rebaixa** `cdp` (90), `lldp` (95) ou `manual`/`confirmed` (100), mas **completa portas ausentes** (`source_interface_id` / `target_interface_id`) e renova `last_seen_at`;
  - Entra em `edge_state::OBSERVED_METHODS` para envelhecimento (`STALE_AFTER_DAYS = 7`).
- **Predicado canônico único de uplink (`topology::inference::provides_uplink_for` / `devices_with_observed_uplink`)**: compartilhado entre `infer_uplinks` e a poda de `subnet_inference` em `store.rs`, impedindo divergência ou flapping. Um enlace só provê uplink quando o outro lado é infraestrutura ou AP (`router`, `firewall`, `switch`, `unmanaged_switch`, `ap`, `access_point`) ou quando o próprio enlace é `mac_fdb` com o observador como `source_device_id`. Assim, dois dispositivos finais (ex.: servidor ↔ NAS) em enlace manual/LLDP não perdem o uplink inferido até o roteador.
- Toda criação, atualização ou poda material publica `topology:updated` no `EventBus` (SSE global, sem polling).

## Consequências

- **Positivas**:
  - Descobre em qual equipamento e porta física (e, nos enlaces switch↔switch / roteador↔AP, nas duas pontas) cada dispositivo está conectado, mesmo sem LLDP/CDP.
  - Reduz drasticamente falsos enlaces diretos ao roteador gerados pela inferência de sub-rede.
  - Parsers e resolvedor 100% puros e determinísticos, testáveis sem hardware nem UDP.
  - Zero quebra de protocolo nos agentes remotos v9 em produção.
- **Trade-offs / trabalho adicional**:
  - Nova tabela `device_fdb_entries` mantida atualizada a cada coleta (com baixo volume: dezenas a centenas de linhas por switch, substituídas por equipamento/fonte).
  - Equipamentos sem SNMP BRIDGE-MIB nem acesso SSH dedicado (ex.: switches não gerenciáveis) continuam dependendo da observação dos vizinhos gerenciáveis ou do cadastro manual.

## Revisão final (2026-12-01)

- **Fase A estrita.** A tolerância por horário e a margem de 5% saíram: um
  retrato sem mudança guarda o horário antigo, e as duas deixavam voltar o
  enlace que pula um switch não gerenciado. Só os MACs virtuais de gateway
  (VRRP/HSRP) ficam fora da interseção.
- **SNMP vazio só vale quando todas as tabelas responderam.** Uma tabela que
  falhou ao lado de um resultado vazio é erro e o retrato anterior fica; com
  dados, vale como retrato parcial.
- **Carência medida de verdade.** Um retrato coletado de novo sem mudança pede
  uma resolução de confirmação (no máximo a cada 15 min), que avança o
  `last_seen_at` dos enlaces válidos; a carência de 1 h passa a contar desde a
  última vez que o enlace foi visto.
- **Superado sai na hora.** Segurar o enlace superado deixaria o host em dois
  lugares: o observador de cima continua vendo o host pelo tronco, então
  "ainda o vê" não separa mudança de oscilação. Fica, de propósito, uma
  oscilação possível quando a atribuição de um cliente Wi-Fi alterna entre o
  AP e a porta do switch — melhor um enlace recriado que um duplicado.
- **Worker antes dos monitores.** `Routine::prepare` (core) roda antes dos
  monitores do ciclo; a rotina de coleta SNMP da Rede liga ali o worker no
  laço contínuo, e a coleta FDB não entra no tempo medido de nenhum monitor.
