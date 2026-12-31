# Monitoramento e Coleta de Tráfego do Firewall

> **Status:** Projeto (Fase de especificação — acompanha [ADR 036](../adr/036-firewall-multi-servidor.md), [`drivers.md`](drivers.md), [`deteccao_ameacas.md`](deteccao_ameacas.md) e [`ux.md`](ux.md)).
> **Escopo:** Coleta, normalização, agregação, enriquecimento, persistência, retenção e entrega em tempo real (SSE) do tráfego para os três alvos suportados — **Servidores Debian/Linux (`nftables`)**, **Roteadores OpenWrt (`fw4`/`uci`)** e **Roteadores MikroTik (`RouterOS`)** — alimentando tanto a visualização animada quanto os detectores de ameaças 24/7.

---

## 1. Objetivos e Invariantes Arquiteturais

O subsistema de tráfego do crate `backend/crates/firewall` (`netmonitor-firewall`) atende **dois consumidores com ritmos opostos**, sem duplicar coleta (DRY) e sem violar as fronteiras de segurança e tempo real do NetMonitor:

1. **Visualização animada em tempo real (`docs/firewall/ux.md`)** — exige atualização fluida (2 s em Debian, 5 s em OpenWrt/MikroTik via SSH ou cadência do Traffic Flow), mostrando fluxos `Internet → Borda → Zonas → Hosts`, aceitos vs. bloqueados, NAT e top talkers. **Só gera carga de coleta ao vivo enquanto houver ao menos uma aba exibindo a tela** (`AGENTS.md §9`).
2. **Detecção de ameaças e histórico 24/7 (`docs/firewall/deteccao_ameacas.md`)** — opera continuamente mesmo quando **ninguém** está com o navegador aberto, com baixo consumo de CPU, RAM, rede e disco.

### Invariantes obrigatórios (`AGENTS.md`)

| Regra | Como este projeto cumpre |
| :--- | :--- |
| **§7 — Agente só disca para fora** | Nenhuma porta é aberta no `netmonitor-agent`. A central liga/desliga o modo ao vivo pelo canal WSS existente (`Command::SetFirewallLive`), análogo ao `Command::SetLive` do Docker ([`backend/crates/nucleo/src/services/agents/background.rs`](../../backend/crates/nucleo/src/services/agents/background.rs)). O receptor UDP opcional de NetFlow/IPFIX/sFlow mora **somente na central**, em portas `> 1024`, nunca no agente. |
| **§7 — Enum fechado + `AGENT_ALLOW` soberano** | Novos comandos entram em [`backend/crates/agent-protocol/src/protocol.rs`](../../backend/crates/agent-protocol/src/protocol.rs) (`PROTOCOL_VERSION` 14 → 15), sob permissões fora do padrão (`Permission::FirewallRead` e `Permission::Firewall`). O agente decide localmente o que aceita. |
| **§7 — API sem privilégios e sem senhas de equipamento** | O processo da API continua com `CapEff` zerado (`setpriv --inh-caps=-all`). Nunca executa `nft`, `conntrack` ou `docker exec`. No Debian, quem lê `nft`/conntrack é o `netmonitor-agent`; no OpenWrt e no MikroTik, toda E/S passa por `DeviceAccess::exec_ssh` (`DeviceTransport`, chave SSH dedicada + TOFU do ADR 016, sem senha no banco). |
| **§9 — Tempo real SÓ via SSE global** | Tudo viaja em `GET /api/events/stream?interest=firewall_traffic` ([`backend/crates/nucleo/src/controllers/events.rs`](../../backend/crates/nucleo/src/controllers/events.rs)). **Nenhum endpoint SSE paralelo** e **zero polling** no Flutter. |
| **§9 — Coletor compartilhado sob demanda** | 1 coleta por alvo atende N abas simultâneas. O interesse é registrado em [`backend/crates/core/src/events/interest.rs`](../../backend/crates/core/src/events/interest.rs) (`interest::FIREWALL_TRAFFIC = "firewall_traffic"`). Sem assinantes, o live desliga. |
| **§3 — PostgreSQL 18 + SQLite (testes)** | Migrations novas em `crates/firewall/src/migrations/`, compatíveis nos dois dialetos, escritas via `shared::transaction::begin_write` e `begin_snapshot_write` (ADR 025). |
| **§10 / ADR 028 — Hexagonal e testável** | Memória de janelas/anéis vive em `FirewallTrafficMemory` (`Clone` + `Arc`), composta dentro da **`FirewallMemory`** única do crate (`shared_store`, implementando `netmonitor_core::memory::IdKeyedMemory` e registrada em `src/registries.rs::install_id_keyed_memories`, mesmo molde de `AlertMemory` junto de `ThreatDetectionMemory`). Funções puras recebem `now: DateTime<Utc>` como parâmetro. |
| **§13 / ADR 017 — Fronteira de crates** | `crates/nucleo` **não depende** de `crates/firewall`. A ingestão de logs de drop no syslog usa inversão de dependência via trait `netmonitor_core::syslog::SyslogObserver` instalada no `shared_store` pelo ponto de montagem (`backend/src/registries.rs`). |

---

## 2. Arquitetura de Ponta a Ponta

```mermaid
flowchart LR
    subgraph Alvos["Alvos Monitorados"]
        DEB["Servidor Debian/Linux\n(netmonitor-agent + CAP_NET_ADMIN)"]
        OWRT["Roteador OpenWrt\n(fw4 + /proc/net/nf_conntrack + logd)"]
        MK["Roteador MikroTik\n(RouterOS SSH + Traffic Flow + syslog)"]
    end

    subgraph Entrada["Camada de Ingestão (Central)"]
        WSS["Canal WSS do Agente\n(Body::Event live / Body::Delivery 1m)"]
        SSH["DeviceAccess::exec_ssh\n(Chave dedicada ADR 016 / DeviceIo)"]
        SYS["Syslog Listener :5514\n(nucleo::syslog::ingest + SyslogObserver)"]
        UDPFLOW["Flow Listener UDP opt-in\n(NetFlow v5/v9 :2055, IPFIX :4739, sFlow :6343)"]
    end

    subgraph Traffic["crates/firewall/src/traffic/"]
        NORM["normalize.rs\n(FlowDelta + DropEvent)"]
        GEO["geoip.rs\n(GeoIpEnricher MMDB opcional)"]
        ENRICH["enrich.rs\n(Zonas + Inventory Cache + RuleId)"]
        AGG["aggregator.rs\n(FirewallTrafficMemory / Top-N)"]
        PIPE["pipeline.rs\n(FirewallTrafficConsumer)"]
    end

    subgraph Saidas["Consumidores e Persistência"]
        SSE["EventBus SSE Global\n(firewall:traffic_snapshot / traffic_frame)"]
        DET["Detecção de Ameaças 24/7\n(deteccao_ameacas.md)"]
        DB["PostgreSQL 18 / SQLite\n(firewall_traffic_1m,\nfirewall_rule_hits_1m,\nfirewall_traffic_hourly)"]
    end

    DEB -->|"WSS saída (live 2s / rollup 60s)"| WSS
    DEB -->|"Syslog drops (rate-limited)"| SYS
    OWRT -->|"SSH live 5s (c/ assinante) / 60s líder"| SSH
    OWRT -->|"Syslog drops (rate-limited)"| SYS
    MK -->|"SSH live 5s (c/ assinante) / 60s líder"| SSH
    MK -->|"Syslog firewall,info (ADR 008)"| SYS
    MK -.->|"Traffic Flow IPFIX/NetFlow (opt-in)"| UDPFLOW

    WSS --> NORM
    SSH --> NORM
    SYS --> NORM
    UDPFLOW -.-> NORM

    NORM --> ENRICH
    GEO --> ENRICH
    ENRICH --> AGG
    ENRICH --> PIPE
    AGG --> PIPE

    AGG -->|"Só se Interests::FIREWALL_TRAFFIC"| SSE
    PIPE -->|"24/7"| DET
    AGG -->|"Rollup 1m / 1h"| DB
```

---

## 3. Análise Comparativa das Fontes de Coleta

Nenhuma fonte isolada entrega **fluxos ativos com bytes/NAT** e **pacotes bloqueados antes do estabelecimento de sessão** ao mesmo tempo. A arquitetura combina fontes complementares normalizadas para o mesmo modelo interno (`NormalizedFlowDelta` + `FirewallDropEvent`).

| Fonte | O que enxerga | Alvos | Latência | Custo no Alvo | Privilégio / Pacote extra | Papel neste Projeto |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Snapshot diferencial de `conntrack`** (`/proc/net/nf_conntrack`, Netlink `NFCT` ou `/ip/firewall/connection`) | Fluxos aceitos e NAT (`src`, `dst`, `sport`, `dport`, `proto`, estado TCP, tupla *reply* para NAT, `packets`/`bytes`) | Debian + OpenWrt + MikroTik | 2 s (Debian) / 5 s (OpenWrt e MikroTik) | Baixo (com teto de linhas/conexões) | Debian: `CAP_NET_ADMIN` no agente; OpenWrt/MikroTik: SSH dedicado (ADR 016), **zero pacote extra** | **Fonte primária de fluxos aceitos e NAT (Dia 1)** |
| **Contadores de regra** (`nft -j list table` ou `/ip/firewall/filter print stats`) | Totais exatos de `packets` e `bytes` por regra (aceitos, drops e rejects) via marcador `nm:` | Debian + OpenWrt + MikroTik | 2 s (live) / 60 s (rollup) | Muito baixo (`percpu` no Linux; nativo no RouterOS) | Mesmo acima, **zero pacote extra** | **Fonte primária de acertos por regra e fallback de vazão quando `nf_conntrack_acct=0`** |
| **Logs de drop/reject via Syslog** (ADR 008) | Pacotes descartados/rejeitados **que não entram no conntrack** (`in/out`, `src/dst`, `proto`, `sport/dport`, flags TCP, `len`, prefixo `NM_FW:<rule8>:<verdict>`) | Debian + OpenWrt + MikroTik | **< 200 ms** (push em tempo real) | Baixo **se** com `limit rate` obrigatório | Nenhum no NetMonitor (reaproveita `:5514` existente) | **Fonte primária de bloqueios em tempo real e port scans (24/7)** |
| **Traffic Flow — NetFlow v5/v9 / IPFIX** | Fluxos agregados com contadores 64-bit exportados via UDP (`:2055` / `:4739`) | **MikroTik (nativo no kernel)**; switches/roteadores corporativos; OpenWrt c/ `softflowd` (opcional) | 10–30 s (`inactive-flow-timeout` / `active-flow-timeout`) | **Muito baixo no MikroTik** (nativo); moderado/alto no OpenWrt (`softflowd`) | Nativo no RouterOS (`/ip/traffic-flow`); listener UDP opt-in na central (`CapEff` zerado) | **Fonte recomendada para MikroTik de alto tráfego (> 2k conns) e opcional em OpenWrt/terceiros** |
| **`nlbwmon` (OpenWrt)** | Contabilidade histórica agregada por MAC/IP na LAN; ativa `nf_conntrack_acct` | OpenWrt (opcional) | 60 s (rollup) | Baixo (RAM proporcional a hosts LAN) | Pacote opcional `nlbwmon` no OpenWrt | **Enriquecimento opcional no rollup de 60 s** quando detectado |
| **sFlow** | Amostragem estatística `1:N` de pacotes (`:6343`) | Switches L2/L3 gerenciáveis | 10–30 s | Hardware offload | Não existe em Debian/OpenWrt/MikroTik padrão | **Extensão futura (Fase 4)** no mesmo listener/interface `TrafficIngestor` |
| **`conntrack -E` (stream Netlink contínuo)** | Eventos `NEW`/`UPDATE`/`DESTROY` por conexão | Debian | Sub-segundo | **Alto sob flood** (risco de `ENOBUFS`) | Exige `conntrack-tools` ou Netlink dedicado | **Descartado no MVP** (ver §10) |

### 3.1 Debian/Linux (`netmonitor-agent`)

- **Requisito de namespace e privilégio no host (§7 / §3):** em `docker-compose.yml`, o `netmonitor-agent` local roda em bridge netns sem `network_mode: host` nem `CAP_NET_ADMIN`. Para monitorar/gerenciar o firewall do host Debian, exige-se binário nativo via systemd com `AmbientCapabilities=CAP_NET_ADMIN` (recomendado) ou container opt-in dedicado com `network_mode: host` + `CAP_NET_ADMIN`. Se `ProbeEnvironment` detectar `in_container` em netns isolado ou ausência de `CAP_NET_ADMIN`, bloqueia a coleta de conntrack/`nft` com `agent_isolated_netns` / `agent_missing_cap_net_admin` para nunca ler ou alterar o namespace de um container por engano.
- **Leitura de `conntrack`:**
  - O agente lê `/proc/net/nf_conntrack` diretamente em Rust (sem shell, via `spawn_blocking`), com fallback para socket Netlink `NETLINK_NETFILTER` (`NFCT`) em kernels compilados com `CONFIG_NF_CONNTRACK_PROCFS=n`.
  - Lê `/proc/sys/net/netfilter/nf_conntrack_count` e `/proc/sys/net/netfilter/nf_conntrack_max` para calcular `conntrackUsagePct`.
  - **Teto de segurança:** `MAX_CONNTRACK_SCAN = 10_000` entradas por amostra.
- **Tratamento de `net.netfilter.nf_conntrack_acct`:**
  - Por padrão, Debian e OpenWrt vêm com `nf_conntrack_acct = 0` (sem `packets=`/`bytes=` nas linhas de conntrack).
  - Quando `nf_conntrack_acct = 1`, `bps` e `pps` por fluxo vêm do delta `(bytes_cur - bytes_prev) / dt` (separando `bytesOut`/`bytesIn` entre as tuplas original e reply).
  - Quando `nf_conntrack_acct = 0`, o sistema **degrada graciosamente** sem quebrar a animação:
    1. A vazão total (`allowedBps`) usa o delta dos contadores das regras/chains `nft` (ou `/proc/net/dev`);
    2. Os fluxos ativos do conntrack continuam no mapa com `conns`, portas, zonas e `natTarget`, marcados com `capabilities.conntrackAccounting: false` e `totals.estimatedBytes: true`;
    3. A UI exibe aviso discreto orientando ativar `sysctl -w net.netfilter.nf_conntrack_acct=1`.
- **Extração de NAT (`natTarget`):**
  - Se `reply.src != orig.dst` ou `reply.sport != orig.dport` → **DNAT / Port Forward** (`verdict = "nat"`, `natTarget = "{reply.src}:{reply.sport}"`).
  - Se `reply.dst != orig.src` → **SNAT / Masquerade** (preserva `srcIp = orig.src` para atribuição correta à zona/host interno).
- **Contadores `nftables`:**
  - Executa `Command::new("nft").args(["-j", "list", "table", "inet", "netmonitor_fw"])` sem shell.
  - Casa `comment "nm:<rule_uuid>"` (alinhado a [`drivers.md`](drivers.md)) para atribuir delta de `packets` e `bytes` ao `ruleId` canônico.
  - Nunca ativa contadores por elemento em sets grandes de blocklist/GeoIP (evita overhead `percpu` no kernel e `ENOBUFS`); contadores ficam nas regras e em contadores nomeados de resumo (`nm_drop_total`, `nm_accept_total`, `nm_invalid_total`, `nm_syn_flood_total`).

### 3.2 OpenWrt (`fw4` via `DeviceAccess::exec_ssh`)

- **Coleta composta em 1 chamada POSIX somente-leitura** (reaproveitando o mesmo padrão validado em [`backend/crates/network/src/topology/fdb/openwrt_adapter.rs`](../../backend/crates/network/src/topology/fdb/openwrt_adapter.rs) sobre chave dedicada Dropbear do ADR 016):
  ```sh
  printf '===CT_META===\n'
  cat /proc/sys/net/netfilter/nf_conntrack_count /proc/sys/net/netfilter/nf_conntrack_max /proc/sys/net/netfilter/nf_conntrack_acct 2>/dev/null
  printf '===CT===\n'
  head -n 4096 /proc/net/nf_conntrack 2>/dev/null
  printf '===NFT===\n'
  nft -j list table inet fw4 2>/dev/null
  ```
- **Rastreabilidade de contadores `fw4`:** alinhado a [`drivers.md`](drivers.md), as regras geradas no UCI usam seção `nm_r_<rule8>` e `option name 'nm:<rule8> <label>'`, que o `fw4` compila em `nft -j` como `comment "!fw4: nm:<rule8> <label>"`. O parser extrai `<rule8>` e resolve para o `ruleId` canônico.
- **Proteção do roteador:** cadência padrão de **5 s** no modo live (configurável 3–10 s), `head -n 4096`, timeout de 4 s e sem sobreposição (`next_wait`, igual a [`backend/crates/network-wifi/src/live.rs`](../../backend/crates/network-wifi/src/live.rs)).
- **`nlbwmon` (opcional):** quando `/usr/sbin/nlbw` é detectado na sondagem (`capabilities.nlbwmon: true`), a rotina de 60 s no líder pode ler `nlbw -c json` para enriquecer totais por MAC/IP local na LAN. Nunca é pré-requisito.

### 3.3 MikroTik (`RouterOS` via `DeviceAccess::exec_ssh` + Traffic Flow + Syslog)

Reaproveita integralmente a infraestrutura MikroTik já existente no repositório:
- **Acesso SSH dedicado (ADR 016):** [`backend/crates/network/src/plugins/dedicated_access/mikrotik.rs`](../../backend/crates/network/src/plugins/dedicated_access/mikrotik.rs) — o usuário `netmonitor` (chave `ed25519` + TOFU) já possui `policy="ssh,read,write,test,policy,sensitive"`, cobrindo todas as leituras de firewall e `/ip/traffic-flow` sem armazenar senha no banco.
- **Parsing `terse`:** reaproveita e promove `split_terse_tokens` de [`backend/crates/network/src/topology/fdb/mikrotik_adapter.rs`](../../backend/crates/network/src/topology/fdb/mikrotik_adapter.rs) para `netmonitor_core::shared` (DRY).
- **Syslog RouterOS (ADR 008):** [`backend/crates/nucleo/src/services/syslog/parser.rs`](../../backend/crates/nucleo/src/services/syslog/parser.rs) já reconhece `topics="firewall,info"`, resgata `<pri>` sem `bsd-syslog=yes` e corrige severidade pelos tópicos.

#### Fontes específicas do MikroTik

1. **Contadores de regras (24/7 no rollup de 60 s + live 5 s):**
   ```ros
   :put "===CT_META==="; /ip/firewall/connection/tracking print terse without-paging; :put "===FILTER==="; /ip/firewall/filter print stats terse without-paging; :put "===NAT==="; /ip/firewall/nat print stats terse without-paging
   ```
   (e `/ipv6/firewall/filter print stats terse without-paging` quando `ipv6` estiver habilitado).
   - Levíssimo (dezenas de linhas), casa `comment="nm:<rule_uuid>"` → `ruleId` e aplica `counter_delta(prev, cur)` com proteção contra reset.
   - Identifica também a regra `action=fasttrack-connection` (e a regra dummy `fasttrack`) para sinalizar `capabilities.fasttrackActive: true` e emitir `routeros_fasttrack_detected`.

2. **Tabela de conexões (`/ip/firewall/connection`, zero-config no Dia 1):**
   - No modo live (só com `Interests::FIREWALL_TRAFFIC`), quando o alvo **não** está enviando Traffic Flow:
     - Verifica `total-entries` em `===CT_META===`. Se `total-entries <= MIKROTIK_SSH_CT_LIMIT` (padrão `2_000`), executa `/ip/firewall/connection print stats terse without-paging where orig-rate>0 or repl-rate>0` (ou `print stats terse without-paging` limitado em RouterOS 6).
     - Extrai `protocol`, `src-address` (`ip:port`), `dst-address` (`ip:port`), `reply-src-address`, `reply-dst-address`, `tcp-state`, `orig-bytes`, `repl-bytes`, `orig-packets`, `repl-packets`, `fasttrack`, `assured`.
     - **NAT automático:** `reply-src-address != dst-address` → `verdict = "nat"` e `natTarget = reply-src-address`.
     - **Proteção contra CPU alta em roteadores grandes (CCR / ISP):** se `total-entries > 2_000` e Traffic Flow não estiver ativo, o coletor pula o dump de conexões via SSH, mantém os contadores de regra + syslog de drops funcionando e exibe sugestão orientativa na UI para ativar `/ip/traffic-flow` (IPFIX).

3. **MikroTik Traffic Flow — NetFlow v5/v9 e IPFIX (nativo, opt-in na central):**
   - Diferente do `softflowd` em OpenWrt pequeno, `/ip/traffic-flow` é nativo no kernel do RouterOS (v6 e v7), levíssimo e suporta **IPFIX com contadores de 64 bits** (`version=ipfix`, `inactive-flow-timeout=15s`, `active-flow-timeout=1m`).
   - Quando o operador habilita o coletor UDP na central (`FLOW_COLLECTOR_ENABLED=true`, portas não-privilegiadas `2055` NetFlow v5/v9 e `4739` IPFIX — `CapEff` zerado, **nunca** no agente, respeitando §7), o próprio driver MikroTik pode gerar o snippet pronto (ou aplicar via configuração) apontando `/ip/traffic-flow/target` para o IP da central (LAN ou túnel WireGuard `wg0`).
   - Assim que chegam pacotes IPFIX/NetFlow válidos de um alvo MikroTik, `capabilities.trafficFlow` passa a `true` e o coletor **dispensa automaticamente** o dump SSH de `/ip/firewall/connection`, mantendo apenas a leitura barata de contadores de regra + syslog de drops!
   - **Limitação conhecida do RouterOS documentada na UI:** conexões aceleradas por **FastTrack** não são exportadas pelo `/ip/traffic-flow` (elas continuam refletidas nos contadores da regra dummy `fasttrack` e no `/ip/firewall/connection`). Quando `capabilities.fasttrackActive && capabilities.trafficFlow`, a legenda de telemetria exibe aviso discreto explicando que o tráfego FastTrack está consolidado nos totais de interface/regra.

4. **Logs de firewall via Syslog remoto (24/7, < 200 ms):**
   - Regras com log gerado pelo driver usam `log=yes log-prefix="NM_FW:<rule8>:<verdict> "` (com `limit=` para conter tempestades de log).
   - O `FirewallSyslogObserver` traz o parser puro `parse_routeros_firewall_log` para o formato nativo do RouterOS:
     ```text
     NM_FW:a1b2c3d4:drop forward: in:ether1 out:bridge, src-mac 00:0c:29:58:2d:aa, proto TCP (SYN), 185.220.101.4:54321->192.168.88.10:22, NAT (185.220.101.4:54321->198.51.100.10:22)->192.168.88.10:22, len 60
     ```
   - Mesmo sem prefixo `NM_FW:`, qualquer linha recebida com `topics` contendo `firewall` e padrão `in:<iface> out:<iface>` + `proto <P>` é parseada como fallback (capturando logs de regras criadas manualmente no Winbox!).

### 3.4 Hook de Syslog na Central (`netmonitor_core::syslog::SyslogObserver`)

Para manter a fronteira do [ADR 017](../adr/017-arquitetura-modular.md) (`crates/nucleo` nunca depende de `crates/firewall`):

1. Novo trait em `backend/crates/core/src/syslog/observer.rs`:
   ```rust
   pub struct SyslogObservation<'a> {
       pub device_id: Option<i64>,
       pub source_ip: &'a str,
       pub received_at: DateTime<Utc>,
       pub hostname: Option<&'a str>,
       pub app_name: Option<&'a str>,
       pub topics: Option<&'a str>,
       pub severity: Option<i16>,
       pub message: &'a str,
   }

   pub trait SyslogObserver: Send + Sync {
       fn on_ingested(&self, obs: &SyslogObservation<'_>);
   }

   #[derive(Clone, Default)]
   pub struct SyslogObservers(Arc<Vec<Arc<dyn SyslogObserver>>>);
   ```
2. Registrado no `shared_store` em [`backend/src/registries.rs`](../../backend/src/registries.rs) (mesmo padrão de `AgentCommandDispatchers` e `AreaPolicies`) e invocado em [`backend/crates/nucleo/src/services/syslog/ingest.rs`](../../backend/crates/nucleo/src/services/syslog/ingest.rs) logo após `self.matcher.record(...)`.
3. **Custo no caminho quente:** zero I/O, zero alocação quando não é log de firewall (fast-path checa `NM_FW:`, `IN=`+`SRC=`, ou `topics` contendo `firewall` + `in:` em ~20 ns).
4. **Parsers puros (`crates/firewall/src/traffic/syslog_parser.rs`):**
   - `parse_netfilter_log`: Debian (`NM_FW:<rule8>:<verdict> `), OpenWrt (`NM_FW:...` ou `@wan[0] (drop):`), UFW/genérico (`IN=... OUT=... SRC=... DST=... LEN=... PROTO=... SPT=... DPT=...` + flags TCP `SYN`/`ACK`/`RST`/`FIN` + `TYPE=`/`CODE=` ICMP).
   - `parse_routeros_firewall_log`: MikroTik (`NM_FW:<rule8>:<verdict> <chain>: in:<in> out:<out>, ... proto <P> (<flags>), <src>:<spt>-><dst>:<dpt>, [NAT (...)], len <len>`).
5. **Proteção contra log flood:** `limit rate` obrigatório nas regras geradas (`drivers.md`), `logd` em RAM no OpenWrt e `RateLimiter` já existente no syslog (`50 msg/s`, rajada `4×` por fonte/hostname).
6. **Persistência opcional em `device_logs`:** por padrão, logs `NM_FW:*` continuam gravados em `device_logs` (respeitando `RETENTION_LOGS_MAX_MB` do ADR 008), mas o alvo pode ativar `skipSyslogDbForFirewallDrops: true` para que o `SyslogObserver` os consuma em memória para tráfego/detecção sem inflar o banco de logs em parques muito ruidosos.

---

## 4. Protocolo do Agente (`agent-protocol` v15) e Ciclo de Coleta

### 4.1 Contrato de Fio (`backend/crates/agent-protocol/src/protocol.rs` e `policy.rs`)

Alinhado integralmente com o [ADR 036](../adr/036-firewall-multi-servidor.md) (`PROTOCOL_VERSION` 14 → 15; agentes na v14 atualizam via `Close` 4426 do ADR 031):

| Permissão (`AGENT_ALLOW`) | Padrão | Escopo |
| :--- | :---: | :--- |
| `Permission::FirewallRead` (`"firewall_read"`) | **não** | `ProbeEnvironment`, `Inspect`, `DryRun`, `ReadCounters`, `Command::SetFirewallLive { intervalMs }` e envio de `AgentEvent::FirewallTrafficLive` / `FirewallTrafficRollup`. Permite mapa animado, contadores e detecção de ameaças sem poder alterar regras. |
| `Permission::Firewall` (`"firewall"`) | **não** | `Apply`, `Confirm`, `Rollback`, `QuickBlock` (add/remove). Em `Policy::from_permissions`, `Firewall` implica automaticamente `FirewallRead`. |

Comandos e eventos de tráfego no enum fechado:

```rust
// Em Command (enum fechado):
Command::SetFirewallLive {
    /// 0 desliga o envio ao vivo; > 0 define a cadência (padrão 2_000 ms, clamp [1_000, 10_000]).
    #[serde(rename = "intervalMs")]
    interval_ms: u64,
}

// Em FirewallCall (além de ProbeEnvironment, Inspect, DryRun, Apply, Confirm, Rollback, QuickBlock):
FirewallCall::ReadCounters

// Em AgentEvent:
/// Efêmero (Body::Event, sem confirmação nem deliveries.jsonl): enviado só quando SetFirewallLive > 0.
AgentEvent::FirewallTrafficLive {
    sample: Box<FirewallTrafficSample>,
}
/// Durável (Body::Delivery + DeliveryAck, a cada 60 s no Sampler): 24/7 mesmo sem abas abertas.
AgentEvent::FirewallTrafficRollup {
    rollup: Box<FirewallTrafficRollup>,
}
```

#### Pré-agregação no Agente (`FirewallTrafficSample` e `FirewallTrafficRollup`)
- **Live (`FirewallTrafficSample`, a cada 2 s só quando `SetFirewallLive > 0`):**
  - O agente mantém o snapshot anterior em memória, calcula deltas locais de `bytes`/`packets`, descarta conexões ociosas (`delta == 0 && !is_new`) da lista detalhada (mantendo-as no `activeConns`), e envia no máximo **top 120 fluxos ativos** + **top 30 fluxos egress** + **contadores delta de regras `nft`** + **estatísticas de conntrack e protocolo** (`activeConns`, `maxConns`, `newConns`, `shortConns`, `conntrackAcctEnabled`, `synPackets`, `udpPackets`, `icmpPackets`, `invalidPackets`).
  - **Custo no túnel WireGuard:** 3–8 KiB por amostra (< 4 KB/s por servidor, **0 B/s** sem abas abertas).
- **Rollup 24/7 (`FirewallTrafficRollup`, a cada 60 s via `Body::Delivery`):**
  - Integrado ao [`backend/crates/nucleo/src/services/agent_runtime/sampler.rs`](../../backend/crates/nucleo/src/services/agent_runtime/sampler.rs) (reaproveita `deliveries.jsonl` + `DeliveryAck` do protocolo 13 e `sanitize_bucket` de [`agents/inbound.rs`](../../backend/crates/nucleo/src/services/agents/inbound.rs)).
  - Carrega totais do minuto por interface/direção, `ruleCounters[]`, `egressFlows[]` (top 50), `authPortBursts[]` (top 30) e `inboundAcceptedPorts[]`.
  - **Custo em idle:** ~3–6 KiB/minuto por servidor (~80 B/s).

### 4.2 Coletor Compartilhado por Interesse (`Interests::FIREWALL_TRAFFIC`)

Segue exatamente o padrão comprovado de [`agents/background.rs`](../../backend/crates/nucleo/src/services/agents/background.rs) (`live_loop` do Docker) e [`network-wifi/src/live.rs`](../../backend/crates/network-wifi/src/live.rs) (mapa Wi-Fi):

```mermaid
sequenceDiagram
    participant UI1 as Aba 1 (Flutter)
    participant UI2 as Aba 2 (Flutter)
    participant SSE as /api/events/stream
    participant INT as Interests (core)
    participant COL as FirewallLiveCoordinator
    participant AG as netmonitor-agent (Debian)
    participant RT as OpenWrt / MikroTik (SSH)

    UI1->>SSE: Conecta ?interest=firewall_traffic
    SSE->>INT: connect("firewall_traffic") [count=1]
    SSE-->>UI1: stream:connected + firewall:traffic_snapshot (cache)
    COL->>INT: is_watched("firewall_traffic") == true
    COL->>AG: Command::SetFirewallLive { intervalMs: 2000 }
    loop A cada 2s (Debian) / 5s (OpenWrt e MikroTik sem Traffic Flow)
        AG-->>COL: Body::Event (FirewallTrafficLive)
        COL->>RT: DeviceAccess::exec_ssh (1 leitura, timeout 4s)
        RT-->>COL: conexões + contadores de regras
        COL->>SSE: publish_snapshot (periodicamente) / publish_ephemeral (frame)
        SSE-->>UI1: firewall:traffic_frame
    end
    UI2->>SSE: Conecta ?interest=firewall_traffic
    SSE->>INT: connect("firewall_traffic") [count=2]
    SSE-->>UI2: stream:connected + firewall:traffic_snapshot (imediato)
    Note over COL,RT: Nenhuma coleta adicional é criada!
    UI1->>SSE: Fecha aba [count=1]
    UI2->>SSE: Fecha aba [count=0]
    Note over COL: Aguarda LIVE_GRACE_SECS (6s) anti-flap
    COL->>AG: Command::SetFirewallLive { intervalMs: 0 }
    Note over COL,RT: Live parado; syslog + rollup 60s + Traffic Flow (se opt-in) seguem 24/7
```

- **Histerese de desligamento (`LIVE_GRACE_SECS = 6` s):** evita liga/desliga durante F5 ou troca rápida de rota/interesse no Flutter (que já faz `_interestDebounce = 300 ms`).
- **Coordenação multi-processo da central (ADR 025 — zero coleta duplicada):**
  - **Alvos OpenWrt e MikroTik (`remote_poller.rs`):** para evitar que duas instâncias da API com abas abertas dobrem as chamadas SSH no mesmo roteador, **apenas o processo líder (`LeaderRole::Scheduler`)** executa o `remote_poller.rs` (tanto a rotina 24/7 de 60 s quanto o modo live de 5 s). Qualquer processo que tenha `Interests::FIREWALL_TRAFFIC` ativo sinaliza o interesse pelo canal `LISTEN`/`NOTIFY` já existente no ADR 025 (`Notice::InterestActive { interest: "firewall_traffic", active, ttl_secs: 15 }`, renovado a cada 10 s enquanto houver aba local); o líder coleta 1 vez por roteador e publica `firewall:traffic_snapshot` / `firewall:traffic_frame` no `EventBus`, que o `EventFanout` distribui a todas as instâncias. Em processo único (`Standalone` / testes), o processo é sempre líder e consulta `Interests::is_watched` diretamente.
  - **Agentes Debian (`Command::SetFirewallLive`):** cada agente está conectado por WebSocket a uma única instância da central; cada processo observa o interesse consolidado (local **ou** remoto via `Notice::InterestActive`) para ligar/desligar `SetFirewallLive` nos agentes conectados a ele — garantindo que uma aba na instância B acione o live de um agente conectado na instância A sem duplicação.
  - **Rollup horário e retenção:** rodam exclusivamente no líder (`LeaderRole::Scheduler` via `Routine` / `RetentionJob` registrados em `AreaRoutines`).

---

## 5. Agregação, Enriquecimento e Pipeline na Central

Organização SOLID em `backend/crates/firewall/src/traffic/`:

```text
backend/crates/firewall/src/traffic/
├── mod.rs              # Exports e fachada de inicialização
├── model.rs            # NormalizedFlowDelta, FirewallDropEvent, FlowWindowSummary, TrafficFrameDto
├── syslog_parser.rs    # Parsers puros: netfilter (Debian/OpenWrt) + RouterOS (MikroTik)
├── conntrack_parser.rs # Parser puro de /proc/net/nf_conntrack + NAT + nf_conntrack_acct
├── mikrotik_parser.rs  # Parser puro de /ip/firewall/connection e filter/nat stats (terse)
├── nft_counters.rs     # Parser puro de nft -j (nm:<uuid> e !fw4: nm:<rule8>) + counter_delta
├── geoip.rs            # GeoIpEnricher opcional (maxminddb + cache LRU + bypass IPs privados)
├── enrich.rs           # Resolução de zonas (CanonicalRuleset), devices.ip_address e ruleId
├── aggregator.rs       # Janela deslizante 10s, anel 60s, Top-N com overflow, nós/arestas
├── memory.rs           # FirewallTrafficMemory (subcomponente composto na FirewallMemory / IdKeyedMemory — ADR 028)
├── coordinator.rs      # FirewallLiveCoordinator (assina Interests::FIREWALL_TRAFFIC)
├── remote_poller.rs    # Coletor SSH compartilhado OpenWrt + MikroTik (5s live / 60s líder)
├── flow_collector.rs   # Listener UDP opt-in NetFlow v5/v9 + IPFIX (MikroTik/terceiros) + sFlow
├── pipeline.rs         # Trait FirewallTrafficConsumer (despacho para detecção e persistência)
├── store.rs            # Gravação de rollups 1m/1h (begin_write / begin_snapshot_write)
└── retention.rs        # FirewallTrafficRetentionJob (RetentionJob — ADR 017)
```

### 5.1 Hierarquia de Nós do Grafo (`Internet → Borda → Zonas → Hosts`)

A função pura `enrich::resolve_endpoints(flow, &ruleset, &inventory_cache)` classifica origem e destino em **4 camadas** determinísticas para a animação (`docs/firewall/ux.md`):

1. **`internet`** (`id: "internet"`): IP público fora de RFC 1918, RFC 4193, CGNAT (`100.64.0.0/10`), link-local e fora das sub-redes declaradas nas zonas do alvo.
2. **`edge`** (`id: "edge:<target_id>"`): o próprio servidor/roteador (fluxos `input` para IP local ou `output` dele).
3. **`zone`** (`id: "zone:<zone_id>"`): zona canônica do `CanonicalRuleset` casada por interface/interface-list (`inIface`/`outIface`) e, como fallback, pela sub-rede CIDR da zona. Carrega `zoneRole` (`wan | lan | vpn | dmz | management | container | custom`).
4. **`host`** (`id: "host:<ip>"`): host interno específico (cruzado em memória com `devices.ip_address` e `device_interfaces` para exibir `deviceId` e nome amigável do equipamento).
   - Apenas os **top 12 hosts internos** por volume/bloqueios aparecem como nós individuais; demais hosts de uma zona são colapsados no nó da própria `zone`, mantendo o canvas limpo e legível.

### 5.2 Agregação Top-N e Proteção contra Alta Cardinalidade

- **Teto em memória por alvo:** `MAX_TRACKED_FLOWS = 2_000` chaves `(src_zone, dst_zone, src_ip, dst_ip, dst_port, proto, verdict)` na janela deslizante de 10 s. Acima disso, novas chaves de baixo volume entram em `overflow` (evicção por menor `bps + blocked_hits * 1000`).
- **Reserva garantida para bloqueios no Top-40 do SSE:**
  Para impedir que um ataque bloqueado (poucos bytes) suma atrás de um download de 500 Mbps:
  - Até **25 vagas** para maiores fluxos `allow`/`nat` ordenados por `bps` (desempate por `conns`);
  - Até **15 vagas garantidas** para maiores fluxos `drop`/`reject` ordenados por `blockedHits` (desempate por `pps`);
  - Vagas não usadas em bloqueados são redistribuídas para `allow`/`nat` (teto total: **40 fluxos por frame**).
  - O restante vai consolidado em `overflow: { otherFlowsCount, otherAllowedBps, otherBlockedPps }`.
- **Anel em memória para Top Talkers recentes (15 min):** além da janela de 10 s da animação e do anel de 30 pontos da série ao vivo, `FirewallTrafficMemory` mantém agregadores de janela curta (15 min) por alvo para responder consultas imediatas de top talkers/portas/origens bloqueadas com custo zero de disco.

### 5.3 Enriquecimento GeoIP / ASN Opcional (`traffic/geoip.rs`)

Serviço único `GeoIpEnricher` (DRY — consumido por `enrich.rs` para a animação e entregue pronto a `@deteccao`):

- **Engine:** crate `maxminddb` lendo arquivos `.mmdb` locais (compatível com **DB-IP Lite** e **MaxMind GeoLite2** Country + ASN).
- **Zero chamada externa:** 100% offline, latência < 5 µs, zero vazamento de IPs da rede.
- **Short-circuit de IPs privados:** RFC 1918, loopback, link-local, CGNAT, multicast e IPv6 ULA retornam `None` sem tocar no `.mmdb`.
- **Cache LRU:** `2_048` entradas `IpAddr → GeoInfo { country, asn, asn_org }` (serializado em JSON como `country`, `asn`, `asnOrg`) recarregável a quente ao atualizar arquivos em `GEOIP_DIR` (padrão `/data/geoip/`).
- **Fora do backup:** assim como `oui_vendors` (`arquitetura.md §6`), arquivos `.mmdb` ficam fora de `GET /api/backup/export`.
- **Degradação limpa:** sem `.mmdb`, opera em modo `Noop` (`capabilities.geoip: false`, campos `null`).

### 5.4 Contrato de Entrada para Detecção 24/7 (`traffic/pipeline.rs`)

Alinhado integralmente com `@deteccao` (#14, #16, #17 e #26):

```rust
#[async_trait]
pub trait FirewallTrafficConsumer: Send + Sync {
    /// Chamado em tempo real (24/7) para cada drop/reject extraído do syslog.
    fn on_drop_event(&self, event: &FirewallDropEvent);

    /// Chamado a cada 2s/5s (live) ou 60s (rollup 24/7) com o resumo da janela.
    async fn on_flow_window(&self, summary: &FlowWindowSummary);
}
```

| Bloco de `FlowWindowSummary` | Campos | Detectores atendidos (`deteccao_ameacas.md`) |
| :--- | :--- | :--- |
| **Metadados** | `targetId`, `windowStart`, `windowEnd`, `windowSecs`, `sourceKind` (`live \| rollup_1m \| traffic_flow`) | Todos |
| **Taxas e Flood (`zoneCounters[]`)** | Por `(zoneId, direction)`: `allowedBytes`, `allowedPps`, `droppedPps`, `rejectedPps`, `synPps`, `udpPps`, `icmpPps`, `invalidPps`, `newConnsPerSec`, `activeConns`, `conntrackUsagePct` | `flood_ddos`, `hourly_baseline_deviation` |
| **Top Origens Bloqueadas (`topDropSources[]`)** | Top 15 por `srcIp`: `srcIp`, `distinctDstPorts`, `sampleDstPorts` (até 16), `dropHits`, `synOnlyCount`, `proto`, `country?`, `asn?`, `asnOrg?` | `port_scan`, `flood_ddos`, `unusual_destination` |
| **Rajadas em Portas Críticas (`authPortBursts[]`)** | Top 30 por `(srcIp, dstPort, proto)` (ex.: 22, 3389, 445, 5900, 8291 Winbox, 8728/8729 API, 80/443): `newConnsCount`, `shortConnCount`, `dropHits`, `country?`, `asn?`, `asnOrg?` | `brute_force` (correlacionado com `SyslogObserver` de falhas de login) |
| **Fluxos de Saída (`egressFlows[]`)** | Top 50 pares `srcIp → dstIp:dstPort/proto` cruzando para zona `wan` (aceitos): `srcIp`, `srcDeviceId?`, `dstIp`, `dstPort`, `proto`, `firstSeenAt`, `lastSeenAt`, `seenTimestamps[]` (até 32 instantes anotados pelo coletor sem depender de `nf_conntrack_timestamp=1`), `connCount`, `bytesOut`, `bytesIn`, `country?`, `asn?`, `asnOrg?` | `unusual_destination`, `suspicious_egress_beacon` |
| **Portas Expostas Aceitas (`inboundAcceptedPorts[]`)** | Portas locais que receberam `accept` vindo de `wan`: `dstIp`, `dstPort`, `proto`, `ruleId?`, `connsCount`, `bytesIn` | `new_exposed_service` |
| **Listas Dinâmicas RouterOS (`dynamicAddressListHits[]`, opcional)** | Preenchido em alvos MikroTik quando há entradas dinâmicas em `/ip/firewall/address-list` (e `/ipv6/firewall/address-list`, ex.: `nm-detect-scan`, `nm-detect-brute`, `psd`/rate-limit): `listName`, `address`, `timeoutRemainingSecs?`, `comment?`, `alreadyBlockedByRule: bool` | `port_scan`, `brute_force`, `flood_ddos` (sinais nativos RouterOS) |
| **Acertos de Regra (`ruleHits[]`)** | `(ruleId, deltaPackets, deltaBytes)` | Uso de regras e detecção de regras mortas |

---

## 6. Contrato dos Eventos SSE (`GET /api/events/stream`)

Todo DTO usa `#[serde(rename_all = "camelCase")]` (`tests/conventions/camel_case.rs`) e exporta bindings `ts-rs`.

### 6.1 Interesse, Audiência e Limite `pg_notify` (ADR 025)

- **Interesse:** `netmonitor_core::events::interest::FIREWALL_TRAFFIC = "firewall_traffic"` em `KNOWN`. No Flutter ([`frontend/lib/core/realtime/sse_service.dart`](../../frontend/lib/core/realtime/sse_service.dart)), a tela chama `acquireInterest('firewall_traffic')` e solta no `dispose()`.
- **Audiência (`EventAudience`, ADR 019):** prefixo `firewall:` na `Area::Core` (conforme [ADR 036](../adr/036-firewall-multi-servidor.md)).
- **Teto de payload ≤ 6 KiB por evento:** garante transporte inline no `pg_notify` (teto 7.900 B do ADR 025) sem transbordar para `event_outbox`. Se um frame exceder `6_000` bytes, o serializador omite primeiro `asnOrg` nos itens de `flows[]` e, se ainda exceder, reduz `flows` dinamicamente de 40 para 25 somando a diferença em `overflow`.

| Evento | Método no `EventBus` | Chave de Snapshot | Comportamento |
| :--- | :--- | :--- | :--- |
| `firewall:traffic_snapshot` | `publish_snapshot` | `firewall-traffic-<targetId>` | Entregue logo após `stream:connected` e `stream:resync` (sem refetch HTTP, §9); atualizado a cada 10 s ou mudança estrutural; removido via `forget_snapshots` quando o alvo desconecta/é removido. |
| `firewall:traffic_frame` | `publish_ephemeral` | — (nunca vai ao `event_outbox`) | Emitido a cada `2_000 ms` (Debian) ou `5_000 ms` (OpenWrt/MikroTik) enquanto `Interests::FIREWALL_TRAFFIC` está ativo. |

### 6.2 Payloads JSON (`camelCase`)

#### `firewall:traffic_snapshot` (estado inicial completo por alvo)
```json
{
  "type": "firewall:traffic_snapshot",
  "timestamp": "2026-12-30T21:00:00Z",
  "data": {
    "targetId": 12,
    "targetName": "gw-matriz-mikrotik",
    "driverKind": "mikrotik_routeros",
    "collectedAt": "2026-12-30T21:00:00Z",
    "sampleIntervalMs": 5000,
    "windowMs": 10000,
    "capabilities": {
      "conntrackAccounting": true,
      "ruleCounters": true,
      "syslogDrops": true,
      "trafficFlow": true,
      "nlbwmon": false,
      "geoip": true,
      "fasttrackActive": true
    },
    "totals": {
      "allowedBps": 18450200,
      "allowedPps": 1920,
      "blockedPps": 42,
      "activeConns": 318,
      "conntrackUsagePct": 1.94,
      "estimatedBytes": false
    },
    "nodes": [
      {
        "id": "internet",
        "label": "Internet",
        "kind": "internet",
        "inBps": 15200000,
        "outBps": 3250200,
        "blockedPps": 42
      },
      {
        "id": "edge:12",
        "label": "gw-matriz-mikrotik",
        "kind": "edge",
        "inBps": 18450200,
        "outBps": 18450200,
        "blockedPps": 42
      },
      {
        "id": "zone:lan",
        "label": "LAN",
        "kind": "zone",
        "zoneId": "lan",
        "zoneRole": "lan",
        "inBps": 14800000,
        "outBps": 3100000,
        "blockedPps": 0
      },
      {
        "id": "host:192.168.10.20",
        "label": "NAS-Synology",
        "kind": "host",
        "zoneId": "lan",
        "zoneRole": "lan",
        "ip": "192.168.10.20",
        "deviceId": 47,
        "inBps": 9200000,
        "outBps": 1400000,
        "blockedPps": 0
      }
    ],
    "flows": [
      {
        "id": "f:192.168.10.20>1.1.1.1:443/tcp:allow",
        "srcNodeId": "host:192.168.10.20",
        "dstNodeId": "internet",
        "srcZone": "lan",
        "dstZone": "wan",
        "srcIp": "192.168.10.20",
        "dstIp": "1.1.1.1",
        "dstPort": 443,
        "proto": "tcp",
        "verdict": "allow",
        "ruleId": "8f3c1a20-0000-4000-8000-000000000001",
        "bps": 9200000,
        "pps": 840,
        "conns": 14,
        "blockedHits": 0,
        "country": "US",
        "asn": 13335,
        "asnOrg": "Cloudflare"
      },
      {
        "id": "f:203.0.113.50>198.51.100.10:8443/tcp:nat",
        "srcNodeId": "internet",
        "dstNodeId": "host:192.168.10.20",
        "srcZone": "wan",
        "dstZone": "lan",
        "srcIp": "203.0.113.50",
        "dstIp": "198.51.100.10",
        "dstPort": 8443,
        "proto": "tcp",
        "verdict": "nat",
        "natTarget": "192.168.10.20:443",
        "ruleId": "8f3c1a20-0000-4000-8000-000000000007",
        "bps": 1850000,
        "pps": 210,
        "conns": 3,
        "blockedHits": 0,
        "country": "BR",
        "asn": 26599,
        "asnOrg": "Telefonica Brasil"
      },
      {
        "id": "f:185.220.101.4>198.51.100.10:8291/tcp:drop",
        "srcNodeId": "internet",
        "dstNodeId": "edge:12",
        "srcZone": "wan",
        "dstZone": "wan",
        "srcIp": "185.220.101.4",
        "dstIp": "198.51.100.10",
        "dstPort": 8291,
        "proto": "tcp",
        "verdict": "drop",
        "ruleId": "8f3c1a20-0000-4000-8000-000000000099",
        "bps": 0,
        "pps": 18,
        "conns": 0,
        "blockedHits": 36,
        "country": "DE",
        "asn": 205100,
        "asnOrg": "F3 Netze e.V."
      }
    ],
    "overflow": {
      "otherFlowsCount": 142,
      "otherAllowedBps": 610200,
      "otherBlockedPps": 4
    },
    "series": [
      {
        "ts": "2026-12-30T20:59:55Z",
        "allowedBps": 17900000,
        "blockedPps": 39,
        "activeConns": 312
      },
      {
        "ts": "2026-12-30T21:00:00Z",
        "allowedBps": 18450200,
        "blockedPps": 42,
        "activeConns": 318
      }
    ]
  }
}
```

#### `firewall:traffic_frame` (tick efêmero)
Carrega `seq` monotônico, `sampleIntervalMs`, `windowMs`, `totals`, `nodes[]`, `flows[]`, `overflow` e apenas `point` (1 novo ponto para a série temporal):

```json
{
  "type": "firewall:traffic_frame",
  "timestamp": "2026-12-30T21:00:02Z",
  "data": {
    "targetId": 12,
    "seq": 482,
    "sampleIntervalMs": 2000,
    "windowMs": 10000,
    "totals": {
      "allowedBps": 19120000,
      "allowedPps": 2010,
      "blockedPps": 48,
      "activeConns": 324,
      "conntrackUsagePct": 1.98,
      "estimatedBytes": false
    },
    "nodes": [],
    "flows": [],
    "overflow": { "otherFlowsCount": 140, "otherAllowedBps": 580000, "otherBlockedPps": 2 },
    "point": {
      "ts": "2026-12-30T21:00:02Z",
      "allowedBps": 19120000,
      "blockedPps": 48,
      "activeConns": 324
    }
  }
}
```

### 6.3 Consultas HTTP Sob Demanda (Não-Live, §9)

| Endpoint | Finalidade | Papel mínimo |
| :--- | :--- | :--- |
| `GET /api/firewall/targets/{id}/traffic/connections?page=&limit=&zone=&verdict=&ip=&port=` | Lista paginada (`{ data, meta }`) de todas as conexões/fluxos rastreados na janela atual em memória (`FirewallTrafficMemory`, até `2_000` fluxos, com `asnOrg` e `natTarget` completos) — atende o botão **"Ver conexões completas"** quando `overflow.otherFlowsCount > 0`. Sob demanda apenas (nunca polling). | `viewer` |
| `GET /api/firewall/targets/{id}/traffic/history?from=&to=&granularity=1m\|1h` | Série histórica (6h / 24h / 7d / 30d) a partir de `firewall_traffic_1m` ou `firewall_traffic_hourly`. | `viewer` |
| `GET /api/firewall/targets/{id}/traffic/top?by=talkers\|ports\|blocked\|rules` | Ranking de top talkers/portas/origens bloqueadas (janela recente em memória de 15 min) e regras mais acionadas (`firewall_rule_hits_1m`). | `viewer` |
| `GET /api/firewall/targets/{id}/traffic/rule-hits?days=14` | Acertos agregados por `ruleId` para auditoria de regras ativas e identificação de **regras mortas** (0 acertos). | `viewer` |

---

## 7. Esquema de Banco, Retenção e Dimensionamento de Custos

Alinhado integralmente ao catálogo consolidado de 10 tabelas do [ADR 036](../adr/036-firewall-multi-servidor.md), o subsistema de tráfego é dono das **3 tabelas de telemetria** em `crates/firewall/src/migrations/` (todas compatíveis com PostgreSQL 18 e SQLite, escritas via `begin_write` / `begin_snapshot_write`, índices nomeados explicitamente e **fora de `BACKED_UP_TABLES`**):

- **O que NÃO persiste:** nunca gravar 5-tuples crus nem frames de 2 s no banco. Top talkers de curto prazo (15 min) vivem no anel de memória `FirewallTrafficMemory` (evolução opcional futura para tabela 5m só se houver demanda de forense de talkers acima de 15 min além de `device_logs` + `alert_events`).

### 7.1 `firewall_traffic_1m` (agregado por minuto)
| Coluna | Tipo PG / SQLite | Descrição |
| :--- | :--- | :--- |
| `id` | `BIGSERIAL` / `INTEGER PK` | Chave primária |
| `target_id` | `BIGINT NOT NULL` FK → `firewall_targets(id) ON DELETE CASCADE` | Alvo |
| `bucket_at` | `TIMESTAMPTZ NOT NULL` | Início do minuto UTC |
| `zone_id` | `VARCHAR(64) NOT NULL` | Zona (`wan`, `lan`, `_all`) |
| `direction` | `VARCHAR(16) NOT NULL` | `input \| output \| forward` |
| `allowed_bytes` | `BIGINT NOT NULL` | Bytes aceitos no minuto |
| `allowed_packets` | `BIGINT NOT NULL` | Pacotes aceitos no minuto |
| `blocked_packets` | `BIGINT NOT NULL` | Pacotes `drop` |
| `rejected_packets` | `BIGINT NOT NULL` | Pacotes `reject` |
| `new_conns` | `INTEGER NOT NULL` | Novas conexões observadas |
| `active_conns_max` | `INTEGER NOT NULL` | Pico de conexões simultâneas |
| `syn_packets` | `BIGINT NOT NULL` | Pacotes SYN |
| `udp_packets` | `BIGINT NOT NULL` | Pacotes UDP |
| `icmp_packets` | `BIGINT NOT NULL` | Pacotes ICMP |
| `invalid_packets` | `BIGINT NOT NULL` | Pacotes `invalid` |
| `conntrack_usage_pct` | `REAL NOT NULL` | Ocupação percentual da tabela conntrack |
| `created_at` | `TIMESTAMPTZ NOT NULL` | Append-only |

- **Índice único:** `ux_fw_traffic_1m_bucket (target_id, bucket_at, zone_id, direction)` — upsert idempotente na entrega confirmada (`Body::Delivery`), igual a `host_metrics_1m` (ADR 011).
- **Índice de purga:** `ix_fw_traffic_1m_bucket_at (bucket_at)`.

### 7.2 `firewall_traffic_hourly` (rollup horário compartilhado com `@deteccao`)
- Agregada a partir de `firewall_traffic_1m` a cada hora no líder (`LeaderRole::Scheduler`), dentro de `begin_snapshot_write` (ADR 025).
- Dimensões `(target_id, hour_at, zone_id, direction)` com `allowed_bytes_sum`, `allowed_packets_sum`, `blocked_packets_sum`, `new_conns_sum`, `active_conns_max`, `syn_packets_sum`, `samples_count`.
- **DRY:** reutilizada diretamente pelo detector `hourly_baseline_deviation` ([`deteccao_ameacas.md`](deteccao_ameacas.md)) e pelos gráficos de 7d/30d.
- **Índice único:** `ux_fw_traffic_hourly_bucket (target_id, hour_at, zone_id, direction)`.

### 7.3 `firewall_rule_hits_1m` (contadores delta por regra)
- Colunas: `id`, `target_id` (FK `CASCADE`), `rule_id` (`VARCHAR(64)`), `bucket_at`, `packets`, `bytes`, `created_at`.
- **Economia:** grava apenas quando `packets > 0` (regras ociosas no minuto ocupam **zero bytes**).
- **Índice único:** `ux_fw_rule_hits_1m_key (target_id, rule_id, bucket_at)`.

### 7.4 Retenção (`FirewallTrafficRetentionJob`)
Implementa `netmonitor_core::routines::RetentionJob`, purgando em lotes de `2_000` linhas com pausa de `100 ms` (padrão [`data_pruner.rs`](../../backend/crates/nucleo/src/services/maintenance/data_pruner.rs)):

| Tabela | Configuração | Padrão | Justificativa |
| :--- | :--- | :---: | :--- |
| `firewall_traffic_1m` | `RETENTION_FIREWALL_TRAFFIC_DAYS` | **14 dias** | Mesmo padrão de `monitor_results`. |
| `firewall_rule_hits_1m` | `RETENTION_FIREWALL_TRAFFIC_DAYS` | **14 dias** | Acompanha `firewall_traffic_1m`. |
| `firewall_traffic_hourly` | `system_settings.history_retention` | **120 dias** (mín. **31 dias**) | Mesmo mecanismo e carência de 7 dias de `monitor_results_hourly` (`arquitetura.md §5`); garante ≥ 4 semanas para baseline horária. |

### 7.5 Orçamento Estimado de Recursos (CPU, RAM, Rede e Disco)

Alvo típico (3 zonas ativas, 15 regras com acertos/min, 500 conexões simultâneas):

| Dimensão | 1 alvo (idle) | 1 alvo (live aberto) | 10 alvos (idle) | 10 alvos (live aberto) | 50 alvos (idle) |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **RAM na central (`FirewallTrafficMemory`)** | ~0,5 MB | ~1,4 MB | ~5 MB | ~14 MB | ~25 MB (teto `2_000` fluxos/alvo) |
| **RAM no OpenWrt / MikroTik** | 0 B extra | 0 B extra (comandos efêmeros com teto) | — | — | — |
| **Rede no túnel VPN / LAN** | ~0,08 KB/s (rollup 1m) | ~3–5 KB/s (Debian 2s) / ~2 KB/s (OpenWrt/MikroTik 5s) | ~0,8 KB/s | ~35 KB/s | ~4 KB/s |
| **Disco/dia (`traffic_1m` + `rule_hits_1m`)** | ~1,1 MB/dia | igual (live não grava!) | ~11 MB/dia | igual | ~55 MB/dia (~770 MB em 14d) |
| **Disco `traffic_hourly` (120d)** | ~1,2 MB total | igual | ~12 MB total | igual | ~60 MB total |

- **20 abas abertas simultâneas:** zero aumento de coleta nos alvos ou de escrita no banco (`EventBus` entrega o mesmo `Arc<EncodedEvent>` pré-serializado uma vez).

---

## 8. Reaproveitamento do Código Existente (DRY)

| Peça existente | Caminho | Reaproveitamento |
| :--- | :--- | :--- |
| Barramento SSE global + `Arc<EncodedEvent>` + `LISTEN`/`NOTIFY` | [`backend/crates/core/src/events/bus.rs`](../../backend/crates/core/src/events/bus.rs) | Transporte único de `firewall:traffic_snapshot` e `firewall:traffic_frame`. |
| Registro de interesses SSE sob demanda | [`backend/crates/core/src/events/interest.rs`](../../backend/crates/core/src/events/interest.rs) | Novo `interest::FIREWALL_TRAFFIC = "firewall_traffic"`. |
| Audiência SSE por área/sessão | [`backend/crates/core/src/events/audience.rs`](../../backend/crates/core/src/events/audience.rs) | Filtra eventos `firewall:*` sem rota paralela. |
| Controle `SetLive` dos agentes | [`backend/crates/nucleo/src/services/agents/background.rs`](../../backend/crates/nucleo/src/services/agents/background.rs) | Mesmo padrão para `Command::SetFirewallLive`. |
| Entrega confirmada `Body::Delivery` + `sanitize_bucket` | [`backend/crates/nucleo/src/services/agents/inbound.rs`](../../backend/crates/nucleo/src/services/agents/inbound.rs) e [`agent_runtime/sampler.rs`](../../backend/crates/nucleo/src/services/agent_runtime/sampler.rs) | Rollup 1m (`AgentEvent::FirewallTrafficRollup`) resiliente a quedas do túnel. |
| Coletor live compartilhado sem sobreposição | [`backend/crates/network-wifi/src/live.rs`](../../backend/crates/network-wifi/src/live.rs) | Modelo `LiveStep` + `next_wait` para `remote_poller.rs` (OpenWrt e MikroTik). |
| Pipeline Syslog (UDP/TCP 5514, `syslog_loose`, RouterOS topics, NAT detector, `Resolver`, `RateLimiter`) | [`backend/crates/nucleo/src/services/syslog/`](../../backend/crates/nucleo/src/services/syslog/) | Alimenta `FirewallSyslogObserver` em < 200 ms via `SyslogObserver` no `core`. |
| Acesso dedicado SSH OpenWrt (Dropbear) e MikroTik (`ed25519`) + parsing `terse` | [`dedicated_access/openwrt.rs`](../../backend/crates/network/src/plugins/dedicated_access/openwrt.rs), [`dedicated_access/mikrotik.rs`](../../backend/crates/network/src/plugins/dedicated_access/mikrotik.rs), [`topology/fdb/openwrt_adapter.rs`](../../backend/crates/network/src/topology/fdb/openwrt_adapter.rs), [`topology/fdb/mikrotik_adapter.rs`](../../backend/crates/network/src/topology/fdb/mikrotik_adapter.rs) | Leitura somente-leitura sem agente extra e sem senhas no banco. |
| Memória invalidada entre processos | `netmonitor_core::memory::IdKeyedMemory` (ADR 028) | `FirewallTrafficMemory` composta na `FirewallMemory` única do crate (junto de `ThreatDetectionMemory`), limpa caches em `truncate`/restore. |
| Cliente SSE Flutter + formatadores canônicos | [`frontend/lib/core/realtime/sse_service.dart`](../../frontend/lib/core/realtime/sse_service.dart) e `frontend/lib/core/utils/formatters.dart` | `acquireInterest('firewall_traffic')`, `formatBps`, `formatBytes`, zero polling. |

---

## 9. Estratégia de Testes

1. **Testes unitários puros (Rust, ADR 028 — sem rede, sem banco, sem `sleep`):**
   - `syslog_parser.rs`: fixtures de Debian (`NM_FW:<rule8>:drop`), OpenWrt (`NM_FW:...` e `@wan[0] (drop):`), MikroTik (`NM_FW:... forward: in:ether1 out:bridge, ..., proto TCP (SYN), ... NAT (...), len 60`) e linhas malformadas/truncadas.
   - `conntrack_parser.rs`: fixtures com `nf_conntrack_acct=1` e `0`, DNAT (`natTarget`), SNAT/Masquerade e IPv6.
   - `mikrotik_parser.rs`: fixtures `terse` de `/ip/firewall/connection print stats` (incluindo `fasttrack=yes` e `reply-src-address`) e `/ip/firewall/filter print stats` (RouterOS v6 e v7).
   - `nft_counters.rs`: parsing de `nft -j` (`comment "nm:<uuid>"` e `comment "!fw4: nm:<rule8> ..."`) + `counter_delta` sob reset (`cur < prev`).
   - `aggregator.rs`: janela deslizante com `now` injetado, reserva de 15 vagas para bloqueados atrás de download grande, proteção sob flood de 10.000 fluxos (`MAX_TRACKED_FLOWS` + `overflow`), garantia de payload serializado `<= 6_000` bytes.
   - `geoip.rs`: short-circuit de IPs privados e lookup com fixture `.mmdb` mínima.
   - `flow_collector.rs`: decodificação de pacotes NetFlow v5, NetFlow v9 (template + data set) e IPFIX (contadores 64-bit) a partir de buffers de bytes locais.
2. **Testes de integração (§3 e §9):**
   - Paridade das 3 tabelas (`firewall_traffic_1m`, `firewall_rule_hits_1m`, `firewall_traffic_hourly`) e upserts em SQLite em memória e PostgreSQL (`NM_TEST_POSTGRES_URL`).
   - **Prova anti-polling (§9):** teste provando que `Interests::connect("firewall_traffic")` ativa `FirewallLiveCoordinator`, que `firewall:traffic_snapshot` + `firewall:traffic_frame` atualizam o estado no Flutter sem chamadas HTTP repetidas, e que soltar o último interesse envia `SetFirewallLive { intervalMs: 0 }` e cessa as coletas SSH em OpenWrt/MikroTik.
   - Convenções: `tests/conventions/camel_case.rs` e `tests/conventions/architecture.rs` (`nucleo` sem dependência de `firewall`).

---

## 10. Riscos, Mitigações e Alternativas Descartadas

### 10.1 Riscos e Mitigações

| Risco | Impacto | Mitigação |
| :--- | :--- | :--- |
| **`nf_conntrack_acct = 0` por padrão** (Debian/OpenWrt) | Fluxos sem `bytes`/`packets` individuais | Fallback de vazão pelos contadores `nft` + `estimatedBytes: true` + orientação clara na UI para habilitar o sysctl. |
| **FastTrack no MikroTik RouterOS** | Fluxos FastTrack não são exportados por `/ip/traffic-flow` e pulam contadores individuais de regras posteriores | Detecção automática (`capabilities.fasttrackActive: true` + `routeros_fasttrack_detected`), contabilização pela regra dummy `fasttrack` e aviso discreto na legenda de telemetria. |
| **Tabela de conexões grande em MikroTik CCR (> 2.000 conns)** | Dump de `/ip/firewall/connection` via SSH consumiria CPU/banda | Conferência prévia de `total-entries`; acima de `MIKROTIK_SSH_CT_LIMIT = 2_000`, pula dump SSH de conexões, mantém contadores/syslog e recomenda ativar `/ip/traffic-flow` (IPFIX). |
| **Log flood / desgaste de flash no OpenWrt** | CPU alta e escrita em flash sob scan/DDoS | `limit rate` obrigatório nas regras geradas (`drivers.md`), `logd` em RAM no OpenWrt e `RateLimiter` no syslog da central (50 msg/s por fonte). |
| **Ataque de alta cardinalidade (IP spoofing / port scan massivo)** | Explosão de RAM e estouro dos 7.900 B do `pg_notify` | Teto `MAX_TRACKED_FLOWS = 2_000`/alvo, Top-40 com reserva de 15 vagas para bloqueados + `overflow`, redução automática para Top-25 se JSON > 6 KiB. |
| **NAT do Docker mascarando IP de origem em Syslog/Traffic Flow** | Origem chega como `172.17.0.1` | Syslog herda `services/syslog/nat.rs` (ADR 008, resolução por hostname); Traffic Flow recomenda `network_mode: host` ou transporte sobre o túnel WireGuard `wg0` da central (sem NAT). |
| **Agente sem `CAP_NET_ADMIN`, em netns isolado ou sem `firewall_read`** | Coleta Debian falha ou leria namespace errado | `ProbeEnvironment` valida `CAP_NET_ADMIN` e recusa `in_container` em netns isolado (`agent_isolated_netns` / `agent_missing_cap_net_admin`); UI indica exatamente o que falta; drops via syslog continuam operando se configurados. |

### 10.2 Alternativas Descartadas

1. **Stream contínuo `conntrack -E` no MVP:** sob flood gera tempestade de eventos netlink com perda por `ENOBUFS`, exige `conntrack-tools` instalado e não reporta vazão de fluxos de longa duração antes do `DESTROY`. O snapshot diferencial + syslog de drops resolve ambos com custo previsível.
2. **`softflowd` obrigatório no OpenWrt:** consome RAM proporcional a conexões simultâneas (arriscado em roteadores de 64–128 MB), exige pacote adicional e não informa pacotes `drop`/`reject`. O coletor UDP de NetFlow/IPFIX é opt-in na central (excelente para MikroTik `/ip/traffic-flow` nativo e switches corporativos, opcional para OpenWrt com RAM folgada).
3. **REST API (`/rest`) ou API binária (8728/8729) no MikroTik para coleta 24/7:** ambos exigem Basic Auth / senha em toda conexão (sem chave SSH), violando o ADR 016 (nenhuma senha de equipamento armazenada no banco). O SSH dedicado `ed25519` já existente + Traffic Flow opt-in cobrem tudo sem guardar senhas.
4. **Endpoint SSE dedicado `/api/firewall/traffic/stream`:** viola `AGENTS.md §9` (barramento único `/api/events/stream`) e duplica bilhetes, controle de presença e audiência (`EventAudience`).
5. **Persistir todos os 5-tuples crus no PostgreSQL:** gera milhões de linhas/dia em redes moderadas sem valor após minutos; anel em memória (15 min) + rollups `1m`/`1h` mantêm ~1,1 MB/dia/alvo.
6. **API externa de GeoIP:** vaza IPs observados, depende de internet e introduz latência; `maxminddb` offline local é sub-microssegundo e privado.
7. **Polling HTTP no Flutter (inclusive como fallback de queda SSE):** proibido por `AGENTS.md §9`; a reconexão usa exclusivamente backoff exponencial do `SseClient` + `firewall:traffic_snapshot` automático em `stream:connected`/`stream:resync`.
