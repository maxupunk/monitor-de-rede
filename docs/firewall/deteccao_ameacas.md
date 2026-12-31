# Detecção de Ameaças e Anomalias de Firewall

> **Fase:** Projeto técnico (complemento do [ADR 036](../adr/036-firewall-multi-servidor.md)).  
> **Documentos irmãos:** [`drivers.md`](drivers.md) · [`monitoramento_trafego.md`](monitoramento_trafego.md) · [`ux.md`](ux.md).  
> **Crate dono:** `backend/crates/firewall` (`netmonitor-firewall`, área `Area::Core` — ADR 017/019).

---

## 1. Visão Geral e Princípios de Projeto

Este documento especifica o **motor de detecção de ameaças e anomalias** do módulo de Firewall multi-servidor — cobrindo **servidores Debian/Linux (`nftables`)**, **roteadores OpenWrt (`fw4`/`uci`)** e **roteadores MikroTik (`RouterOS` v7+, com suporte limitado a v6)**. O motor analisa sinais normalizados de tráfego, logs de firewall/autenticação, estado observado do ruleset, *address-lists* dinâmicas do RouterOS e listas opcionais de reputação para detectar oito classes de ameaças e propor mitigação segura em **1 clique com expiração**.

### Invariantes Arquiteturais (`AGENTS.md`)

1. **Fonte única de alertas — DRY absoluto (§10/§11):** nenhum detector escreve diretamente em `alert_events` nem dispara canais de notificação por conta própria. Todos os detectores produzem um `AlertDataset` (`netmonitor_core::alerts::contracts::AlertDataset`) e entregam ao motor de alertas existente (`crates/nucleo/src/services/alerts/manager.rs`) via `CentralServices::evaluate_alert`. Com isso, o módulo herda gratuitamente:
   - regras editáveis e catálogo (`alert_rules`, `GET/POST /api/alert-rules/catalog`),
   - máquina de estados completa (`Active`, `Acknowledged`, `Silenced`, `Recovering`, `Flapping`, `Resolved` em `state_machine.rs`),
   - higiene de notificações (`notifications/policy.rs`, `outbox.rs`: cooldown, agrupamento/digest, silêncio e janelas de manutenção) e todos os canais existentes (`email`, `telegram`, `discord`, `webhook`, `webpush`),
   - entrega em tempo real via SSE existente (`alert:triggered`, `alert:updated`, `alert:resolved` em `crates/core/src/alerts/feed.rs`),
   - triagem pelo Decisor (`crates/core/src/alerts/triage.rs`) e visibilidade pelo Assistente IA.
2. **Detecção 24/7 sem violar o §9 (SSE sob demanda, polling proibido):** o stream animado de alta cadência (`firewall:traffic_frame`, 2 s Debian / 5 s OpenWrt e MikroTik) só roda enquanto há aba com `?interest=firewall_traffic` (`netmonitor_core::events::interest::FIREWALL_TRAFFIC`). Sem assinantes, a detecção continua operando 24/7 consumindo:
   - o hook O(1) de ingestão de syslog (`netmonitor_core::syslog::SyslogObserver`) para drops `NM_FW:<rule8>:<verdict> ` e falhas de autenticação (incluindo tópicos `firewall,info` e `system,error,critical` do RouterOS tratados pelo ADR 008),
   - o rollup periódico de 60 s (`FlowWindowSummary` via `AgentEvent::FirewallTrafficRollup` com entrega confirmada no Debian, rotina leve no líder para OpenWrt/MikroTik e receptor passivo opcional de Traffic Flow NetFlow/IPFIX do MikroTik — mesmo padrão `SetLive` vs. rollup de 1 min do ADR 011),
   - a auditoria periódica de drift (`FirewallDriver::inspect`) no líder (ADR 025).
3. **Hexagonal onde rende (ADR 028):**
   - Toda função de detecção é **pura**: recebe os sinais já agregados e o instante `now: DateTime<Utc>` como parâmetro — testável sem banco, sem rede e sem `sleep`.
   - Todo estado em memória chaveado por `target_id`/`device_id` vive em `ThreatDetectionMemory`, composto dentro da `FirewallMemory` do crate (`shared_store`, implementando `netmonitor_core::memory::IdKeyedMemory` e registrada em `src/registries.rs::install_id_keyed_memories`, no mesmo molde de `AlertMemory` com `ToleranceTracker` + `BaselineCache`). **Zero `static` de domínio.**
4. **Sem IPS autônomo silencioso (§7 — fronteiras de segurança):** o motor **detecta, pontua e sugere**, mas **nunca bloqueia um IP automaticamente por padrão**. O bloqueio de 1 clique (`QuickBlock`) exige papel `admin` (`Role::can_manage_firewall`), confirmação de TTL e validação obrigatória contra a trava anti-lockout (`managementGuard`, IP da central, túnel VPN e `shared::client_addr` da sessão).
5. **Reputação e GeoIP 100% opcionais e locais:** nenhuma consulta HTTP externa acontece no caminho quente. GeoIP/ASN é resolvido offline por `GeoIpEnricher` (`crates/firewall/src/traffic/geoip.rs`, MMDB local) e listas de reputação são sincronizadas em segundo plano no líder, operando em *fail-open* em instalações sem internet.

### Fluxo Ponta a Ponta

```mermaid
flowchart LR
    subgraph Fontes["Fontes normalizadas (24/7 + live)"]
        SYS["SyslogObserver (O(1) em syslog/ingest.rs)\ndrops NM_FW + falhas SSH/auth + config_changed"]
        TRAF["FirewallTrafficConsumer (monitoramento_trafego.md)\nFlowWindowSummary (2s live / 60s rollup)"]
        HOUR["firewall_traffic_hourly\n(rollup horário, mín. 31 dias)"]
        INSP["FirewallDriver::inspect\nObservedState (stateHash, exposedWanPorts, driftDiff)"]
        REP["ReputationIndex (opcional)\nradix-trie em memória (offline-safe)"]
    end

    subgraph Engine["crates/firewall/src/detection/"]
        MEM["ThreatDetectionMemory\n(IdKeyedMemory no shared_store)"]
        DET["DetectionEngine\n8 detectores puros (now injetado)\n+ Supressões + Colapso distribuído"]
        DS["FirewallThreatDataset\n(impl AlertDataset, eventType='firewall_threat')"]
    end

    subgraph Central["Núcleo existente (DRY)"]
        MGR["alerts::manager::evaluate\n(alert_rules + state_machine + silence)"]
        DB[("alert_events\n+ notification_outbox")]
        CH["Canais: Email, Telegram,\nDiscord, Webhook, Web Push"]
        SSE["EventBus (/api/events/stream)\nalert:* + firewall:threat_detected (efêmero)"]
    end

    subgraph Acao["Ação de 1 clique (admin)"]
        UI["AlertActionContribution\n(Central de Alertas + Tela Firewall)"]
        QB["POST /api/firewall/targets/{id}/quick-blocks\nTrava anti-lockout (422) + Auditoria"]
        DRV["FirewallDriver::quick_block\nnft set / fw4 ipset / RouterOS address-list"]
    end

    SYS --> DET
    TRAF --> DET
    HOUR --> DET
    INSP --> DET
    REP --> DET
    MEM <--> DET
    DET --> DS
    DS -->|"CentralServices::evaluate_alert"| MGR
    MGR --> DB
    DB --> CH
    MGR --> SSE
    DET -.->|"destaque visual (< 2 KiB)"| SSE
    SSE --> UI
    UI --> QB
    QB --> DRV
```

---

## 2. Reaproveitamento do Código Existente e Estrutura de Módulos

### Mapa de Reaproveitamento (DRY)

| Peça existente no repositório | Caminho | Como `detection/` a reaproveita |
| :--- | :--- | :--- |
| Contrato de dataset de alerta | `backend/crates/core/src/alerts/contracts.rs` | `FirewallThreatDataset` implementa `AlertDataset`; escopos via novos construtores em `AlertScopeKey`. |
| Vocabulário de campos | `backend/crates/core/src/alerts/fields.rs` | Adiciona constantes `FIREWALL_*` no mesmo vocabulário único avaliado por `evaluator.rs`. |
| Motor e máquina de estados | `backend/crates/nucleo/src/services/alerts/manager.rs`, `state_machine.rs`, `silence.rs`, `actions.rs` | Recebe fatos via `CentralServices::evaluate_alert`; deduplicação pelo índice parcial `alert_events_open_rule_scope_unique`. |
| Classificação do episódio | `backend/crates/nucleo/src/services/alerts/problem_kind.rs` | Nova variante `ProblemKind::FirewallThreat` com rótulo `"ameaça no firewall"` e extração do valor observado. |
| Catálogo e provisionamento único | `backend/crates/nucleo/src/services/alerts/catalog/templates.rs`, `catalog/once.rs` | Nova `AlertCategory::Firewall` (`Area::Core`) + 8 templates aplicados 1 vez em `ensure_firewall_defaults` (`alerts.firewall_defaults_applied`). |
| Matemática de baseline e Z-Score | `backend/crates/nucleo/src/services/alerts/baseline.rs` | Reaproveita o modelo de piso de variância, banda 3σ e cache TTL com `now` injetado (`BaselineCache`), evoluído para estratificação horária. |
| Padrão horário e heatmap | `backend/crates/nucleo/src/services/monitoring/heatmap.rs`, `services/ai_tools/analysis.rs` (`get_hourly_pattern`) | Mesma semântica de agregação por hora local (0..23) em fuso configurável (`calculate_hourly_heatmap_in`) e ferramenta IA irmã `get_firewall_hourly_pattern`. |
| Matcher e ingestão de syslog | `backend/crates/nucleo/src/services/syslog/ingest.rs`, `matcher.rs` (`log_login_failure`, `log_config_changed`) | Consome o novo `netmonitor_core::syslog::SyslogObserver` na ingestão O(1) para correlacionar falhas SSH/Dropbear/RouterOS e alterações de config sem duplicar listener. |
| Canais e política de notificação | `backend/crates/nucleo/src/services/notifications/{outbox.rs, policy.rs, channels/*}` | Entrega automática em Email, Telegram, Discord, Webhook e Web Push com cooldown, digest e janelas de manutenção. |
| Memória de processo (ADR 028) | `backend/crates/core/src/memory.rs` (`IdKeyedMemory`, `IdKeyedMemories`) | `ThreatDetectionMemory` composta em `FirewallMemory` (registrada em `src/registries.rs::install_id_keyed_memories`); zerada no restore de backup e `truncate` e propagada via `Notice::MemoryReset`. |
| IP real do operador | `backend/crates/core/src/shared/client_addr.rs` (`client_ip`) | Usado pela trava anti-lockout do `quick_block` para impedir que o operador bloqueie a própria sessão. |
| Transações seguras PG + SQLite | `backend/crates/core/src/shared/transaction.rs` (`begin_write`) | Toda gravação em `firewall_known_services`, `firewall_threat_suppressions`, `firewall_quick_blocks` e `firewall_reputation_*`. |
| Pipeline de tráfego e GeoIP | `backend/crates/firewall/src/traffic/{pipeline.rs, geoip.rs}` (`monitoramento_trafego.md`) | Implementa `FirewallTrafficConsumer` (`on_drop_event` + `on_flow_window`), lê `country`/`asn`/`asnOrg` já resolvidos e consulta `firewall_traffic_hourly`. |
| Acesso dedicado e parsing MikroTik | `backend/crates/network/src/plugins/dedicated_access/mikrotik.rs`, `topology/fdb/mikrotik_adapter.rs`, `crates/vpn/src/profiles/mikrotik.rs` | Reaproveita o usuário SSH `netmonitor` (chave `ed25519` ADR 016, sem senha no banco), o parser `terse` do RouterOS e `escape_routeros` (promovido para `netmonitor_core::shared`) no `DriverKind::MikrotikRouterOs`. |
| Parser syslog multi-dialeto (ADR 008) | `backend/crates/nucleo/src/services/syslog/parser.rs`, `docs/adr/008-syslog-parser.md` | Resgate do `<pri>` e severidade por tópicos do RouterOS (`system,error,critical`, `firewall,info`), inclusive sem `bsd-syslog=yes`, garantindo extração confiável de drops e falhas de login WinBox/SSH/API. |
| Ação no cartão de alerta (Flutter) | `frontend/lib/areas/area_contribution.dart` (`AlertActionContribution`) | Registra contribuições em `ProductArea.core` filtradas por `data['eventType'] == 'firewall_threat'`. |

### Organização de Módulos (`backend/crates/firewall/src/detection/`)

```text
backend/crates/firewall/src/detection/
├── mod.rs                # DetectionEngine: orquestra consumo, supressões, colapso distribuído e entrega ao AlertDataset
├── memory.rs             # ThreatDetectionMemory (impl IdKeyedMemory) + janelas limitadas em memória
├── dataset.rs            # FirewallThreatDataset (impl AlertDataset) + SuggestedAction + payload camelCase
├── suppressions.rs       # Avaliação pura de firewall_threat_suppressions + allowlist nativa do NetMonitor
├── syslog_hook.rs        # Implementação de netmonitor_core::syslog::SyslogObserver (auth failures + config_changed)
├── quick_block.rs        # Serviço de bloqueio 1 clique + trava anti-lockout + reaper de expiração/reconciliação
├── reputation/
│   ├── mod.rs            # ReputationIndex (radix-trie em memória, RwLock/ArcSwap, lookup O(prefix))
│   ├── feeds.rs          # Catálogo curado de feeds opcionais (Spamhaus DROP, FireHOL L1, Feodo, ET, Tor)
│   └── sync.rs           # Rotina periódica no líder (ETag/If-Modified-Since, validação anti-SSRF, fail-open)
└── detectors/
    ├── mod.rs            # ThreatKind, ThreatFinding, ThreatEvidence, trait pura de avaliação
    ├── port_scan.rs      # Detector 1: vertical, sweep multi-alvo e stealth (SYN/FIN/NULL/Xmas)
    ├── brute_force.rs    # Detector 2: conntrack/drops + correlação syslog auth
    ├── flood_ddos.rs     # Detector 3: SYN/UDP/ICMP/INVALID flood + saturação conntrack
    ├── unusual_dest.rs   # Detector 4: países/ASNs incomuns + reputação
    ├── hourly_baseline.rs# Detector 5: desvio estratificado por (hora 0..23, dia útil/fim de semana)
    ├── exposed_service.rs# Detector 6: novo serviço exposto (ObservedState + wanAcceptedPorts)
    ├── config_drift.rs   # Detector 7: alteração fora do sistema (stateHash + driftDiff + syslog)
    └── beaconing.rs      # Detector 8: periodicidade outbound (CV robusto + regularidade de bytes)
```

### Contrato de Entrada Consumido de `@trafego`

`DetectionEngine` implementa `FirewallTrafficConsumer` (`crates/firewall/src/traffic/pipeline.rs`):

- **`on_drop_event(&FirewallDropEvent)`** (tempo real, via `SyslogObserver` na ingestão do syslog): `targetId`, `deviceId`, `occurredAt`, `srcIp`, `dstIp`, `srcPort`, `dstPort`, `proto`, `inIface`, `outIface`, `verdict`, `ruleShortId?`, `tcpFlags`, `packetLen`.
- **`on_flow_window(&FlowWindowSummary)`** (2 s quando live Debian / 5 s OpenWrt e MikroTik, 60 s no rollup 24/7 — §5.4 de `monitoramento_trafego.md`):
  - `zoneCounters[]`: por `(zoneId, direction)` — `allowedBytes`, `allowedPps`, `droppedPps`, `rejectedPps`, `synPps`, `udpPps`, `icmpPps`, `invalidPps`, `newConnsPerSec`, `activeConns`, `conntrackUsagePct`.
  - `topDropSources[]`: top 15 por `srcIp` — `distinctDstPorts`, `sampleDstPorts` (até 16), `dropHits`, `synOnlyCount`, `proto`, `country?`, `asn?`, `asnOrg?`.
  - `authPortBursts[]`: top 30 por `(srcIp, dstPort, proto)` (portas críticas: `22`, `3389`, `445`, `5900`, `8291` WinBox, `8728`/`8729` API, `80`/`443` etc.) — `newConnsCount`, `shortConnCount`, `dropHits`, `country?`, `asn?`.
  - `egressFlows[]`: top 50 pares `srcIp → dstIp:dstPort/proto` aceitos cruzando para zona `wan` — `srcDeviceId?`, `firstSeenAt`, `lastSeenAt`, `seenTimestamps[]` (até 32 instantes anotados pelo coletor sem depender de `nf_conntrack_timestamp=1`), `connCount`, `bytesOut`, `bytesIn`, `country?`, `asn?`, `asnOrg?`.
  - `inboundAcceptedPorts[]`: portas locais `(dstIp, dstPort, proto)` que receberam tráfego `accept` vindo de zona `wan` — `ruleId?`, `connsCount`, `bytesIn`.
  - `dynamicAddressListHits[]` *(opcional, proveniente do `inspect`/rollup MikroTik RouterOS)*: novas entradas observadas em `/ip/firewall/address-list` (e `/ipv6/firewall/address-list`) de listas dinâmicas de segurança monitoradas (ex.: `nm-detect-scan`, `nm-detect-brute` ou listas nativas `psd`/rate-limit configuradas pelo operador), trazendo `listName`, `address`, `timeoutRemainingSecs?`, `comment?`, `alreadyBlockedByRule: bool`.

---

## 3. Especificação dos 8 Detectores de Ameaça

### Resumo Comparativo

| # | `threatKind` | Fonte primária | Cadência | Limiar padrão | Severidade padrão | Auto-resolução | Ação principal (1 clique) |
| :-: | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | `port_scan` | `FirewallDropEvent` + `topDropSources[]` | Tempo real / 60 s | ≥ 15 portas distintas / 60 s (ou ≥ 5 alvos / 120 s) | `warning` (`critical` se reputação/serviço) | Sim (janela 5 min sem hits) | Bloquear IP (ingress, 24 h) |
| 2 | `brute_force` | `SyslogObserver` (auth) + `authPortBursts[]` | Tempo real / 60 s | ≥ 10 falhas login / 5 min **ou** ≥ 20 conns curtas / 60 s | `warning` (`critical` se distribuído ou sucesso pós-rajada) | Sim (janela 10 min sem hits) | Bloquear IP (ingress, 24 h) |
| 3 | `flood_ddos` | `zoneCounters[]` + `topDropSources[]` | 2 s live / 60 s rollup | `synPps ≥ 200` ou `udpPps ≥ 1000` ou `conntrack ≥ 80%` | `warning` (`critical` se `conntrack ≥ 92%` ou ≥ 5× limiar) | Sim (2 janelas abaixo de 70% do limiar) | Bloquear IP (single-source) ou ativar rate-limit |
| 4 | `unusual_destination` | `egressFlows[]` + `GeoIpEnricher` + `ReputationIndex` | 60 s | Match reputação **ou** país/ASN inédito (14 d) + ≥ 1 MiB ou ≥ 5 conns | `warning` (`critical` se C2/botnet outbound) | Sim (24 h sem novo fluxo ou bloqueado) | Bloquear IP (egress, 24 h) ou confiar no ASN/país |
| 5 | `hourly_baseline_deviation` | `firewall_traffic_hourly` + `firewall_traffic_1m` | 5 min (múltiplo) | `zRobust ≥ 3.5σ` + `ratio ≥ 3.0×` + piso absoluto por 15 min | `warning` (`critical` se saída madrugada ≥ 5σ + ≥ 100 MiB) | Sim (2 ciclos dentro da banda 2.5σ) | Filtrar tráfego na janela / bloquear top destino |
| 6 | `new_exposed_service` | `ObservedState.exposedWanPorts` + `inboundAcceptedPorts[]` | No `inspect` (5 min) + 60 s | 1 porta nova em regra `wan` **ou** ≥ 3 conns aceitas / 5 min | `warning` (`critical` em portas sensíveis: 22, 3389, DB, Docker) | Sim (ao aprovar ou fechar porta) | Aprovar serviço esperado ou criar regra `drop` |
| 7 | `config_drift` | `FirewallDriver::inspect` (`stateHash`, `driftDiff`) | 5 min (líder) | 2 leituras divergentes consecutivas fora de `Apply` | `warning` (`critical` se quebrou `managementGuard` ou `input=accept`) | Sim (ao reaplicar ou importar revisão) | Abrir diff (Reaplicar ou Importar) |
| 8 | `suspicious_egress_beacon` | `egressFlows[]` (anel 2 h de timestamps + bytes) | 5 min | `N ≥ 10` intervalos, `beaconScore ≥ 0.80` (`CV_r ≤ 0.15`, `CV_bytes ≤ 0.25`) | `warning` (`critical` se `score ≥ 0.90` ou match reputação) | Sim (2 h sem novo pulso ou bloqueado) | Bloquear destino (egress, 24 h) ou marcar legítimo |

---

### 3.1. Varredura de Portas (`port_scan`)

- **Sinais observados:**
  1. **Varredura vertical (1 origem → N portas num alvo):** contagem de portas destino distintas (`distinctDstPorts`) em `FirewallDropEvent` + `FlowWindowSummary.topDropSources[]` para o mesmo `(targetId, srcIp)` numa janela deslizante de 60 s.
  2. **Varredura horizontal / sweep (1 origem → mesma porta em N alvos da frota):** correlação global na central (`ThreatDetectionMemory.fleet_scan`) contando quantos `targetId` distintos receberam drops/SYNs do mesmo `srcIp` na mesma porta (ou em múltiplas portas) em 120 s.
  3. **Varredura stealth (flags anômalas):** pacotes com `tcpFlags` inválidos (`NULL` = nenhuma flag, `FIN-only`, `Xmas` = `FIN+PSH+URG`, `SYN+FIN`) capturados via `FirewallDropEvent` (inclusive linhas `firewall,info` do RouterOS no formato `proto TCP (SYN), src:port->dst:port`).
  4. **Sinal nativo do MikroTik RouterOS (`psd` / address-list dinâmica):** se o alvo RouterOS tiver detecção nativa (`psd=21,3s,3,1 action=add-src-to-address-list`) alimentando uma lista dinâmica observada em `dynamicAddressListHits[]`, cada nova entrada gera evidência imediata no `port_scan` (marcando se já está em lista de bloqueio local).
- **Limiares padrão:**
  - Vertical: `distinctDstPorts >= 15` em `60 s` (TCP ou UDP).
  - Horizontal (frota): `distinctTargets >= 5` em `120 s` (requer ≥ 5 alvos cadastrados; com 3–4 alvos, limiar = `3`).
  - Stealth: `stealthPackets >= 5` em `60 s`.
- **Como evitar falsos positivos:**
  - **Exclusão automática do próprio NetMonitor:** IPs da central, dos `probes`/agentes cadastrados e alvos de `discovery_runs` ou `port-scan` ativos no intervalo `[now - 120s, now]` são ignorados (o próprio NetMonitor faz varredura de rede via ADR 002!).
  - **Portas efêmeras de retorno:** descartar drops com `dstPort >= 32768` quando `tcpFlags` contiver `ACK`/`RST`/`FIN` (pacotes tardios de conexão já expirada no conntrack — clássico falso positivo de firewall stateful).
  - **Tráfego interno confiável:** origens pertencentes à zona `management` ou listadas em `firewall_threat_suppressions` não disparam (exceto se o operador ativar explicitamente varredura interna).
  - **Colapso distribuído:** se mais de 10 `srcIp` distintos dispararem `port_scan` no mesmo alvo simultaneamente, colapsa em 1 alerta `firewall:port_scan:{target_id}:distributed`.
- **Severidade:** `warning` por padrão. Sobe para `critical` se o `srcIp` também estiver em `ReputationIndex` **ou** se após a varredura houver conexão aceita (`allow`) vinda do mesmo `srcIp` para uma porta descoberta.
- **Ação sugerida:**
  - Primária: `quick_block_ip` (`direction: "ingress"`, TTL padrão `86400` = 24 h; opções `1h`, `24h`, `7d`, `permanente`; com opção "Aplicar em todos os alvos" quando for sweep horizontal).
  - Secundárias: `filter_traffic` (filtrar mapa pelo `srcIp`), `add_suppression` ("Ignorar este IP/CIDR").
- **Escopo e recuperação:** `AlertScopeKey::firewall_threat("port_scan", target_id, src_ip)` → `firewall:port_scan:{target_id}:{src_ip}`. Resolve automaticamente após `recovery_window_seconds = 300` (5 min) sem novas sondagens.

---

### 3.2. Força Bruta (`brute_force`)

- **Sinais observados (correlação de duas fontes):**
  1. **Sinal de aplicação via `SyslogObserver` (alta precisão):** observa na ingestão do syslog (`crates/nucleo/src/services/syslog/ingest.rs`) padrões de falha de autenticação já conhecidos no `matcher.rs` (`log_login_failure`) estendidos com extração de IP de origem para os dialetos do NetMonitor:
     - OpenSSH (`sshd`): `Failed (password|publickey) for (invalid user )?\S+ from (?P<ip>...)` / `Invalid user \S+ from (?P<ip>...)`
     - Dropbear (OpenWrt): `Bad password attempt for '\S+' from (?P<ip>...):\d+` / `Login attempt for nonexistent user from (?P<ip>...):\d+`
     - **MikroTik RouterOS (`system,error,critical` e `system,info,account`, ADR 008):** `login failure for user (?P<user>\S+) from (?P<ip>...) via (?P<service>winbox|ssh|api|api-ssl|web|ftp|telnet)` — extraindo IP, usuário e serviço específico atacado (`winbox`, `ssh`, `api`, `api-ssl`, `web`, `ftp`, `telnet`) para enriquecer `evidence.service` e priorizar mitigação.
     - Serviços comuns (PostgreSQL `password authentication failed`, nginx/LuCI HTTP 401/403).
  2. **Sinal de rede via `FlowWindowSummary.authPortBursts[]`:** alta taxa de `newConnsCount` + `shortConnCount` (conexões TCP encerradas em `< 5 s` com `< 4 KiB`) ou `dropHits` direcionados a portas de autenticação sensíveis (`22`, `2222`, `3389`, `5900`, `21`, `25`, `587`, `5432`, `3306`, `6379`, **`8291` WinBox**, **`8728`/`8729` RouterOS API/API-SSL**, `8443`, `443` quando configurado), além de `dynamicAddressListHits[]` quando o RouterOS já aplica estágios clássicos `ssh_stage1..3`/`winbox_blacklist` via `/ip/firewall/address-list`.
  3. **Sinal de comprometimento (escalonamento):** evento de **login aceito** no syslog vindo do mesmo `srcIp` até 15 min depois de uma rajada de falhas — cobrindo OpenSSH (`Accepted password|Accepted publickey`), Dropbear (`Password auth succeeded`) e **RouterOS (`user \S+ logged in from (?P<ip>...) via (winbox|ssh|api|api-ssl|web)`)**.
- **Limiares padrão:**
  - Via syslog (por `(targetId, srcIp)`): `failedAuthCount >= 10` em `300 s` (5 min).
  - Via conntrack/firewall sem syslog (por `(targetId, srcIp, dstPort)`): `shortConnCount >= 20` em `60 s` na mesma porta de autenticação.
  - Distribuído (vários IPs atacando o mesmo alvo/porta): `totalFailedAuth >= 30` vindos de `>= 5` IPs distintos em `300 s`.
- **Como evitar falsos positivos:**
  - **Coexistência limpa com `log_login_failure`:** a regra genérica `log_login_failure` do `syslog/matcher.rs` conta falhas por *dispositivo* sem agrupar por IP atacante nem oferecer bloqueio no firewall. Quando o alvo possui `firewall_targets` ativo, o catálogo recomenda usar `fw_brute_force` (com extração de IP e ação de 1 clique) e o detalhe do alerta referencia o mesmo `device_id`, evitando duplicação ruidosa (documentado na tela do catálogo).
  - **Whitelist do próprio NetMonitor:** ignorar acessos da central via `DeviceTransport` (plugins SSH / coleta FDB / `OpenwrtFw4` driver) e sondas de monitores TCP cadastrados na tabela `monitors` para aquela porta!
  - **CIDRs de gerência / VPN:** elevar o limiar em 3× para origens da zona `management`/`vpn` (um administrador errando senha 3 vezes não deve disparar alarme de ataque externo).
- **Severidade:** `warning` em tentativas bloqueadas/recusadas de 1 IP; **`critical`** se: (a) ataque distribuído em andamento, (b) `srcIp` presente em lista de reputação, ou (c) **sucesso de login detectado logo após rajada de falhas** (`possible_compromise = true`).
- **Ação sugerida:**
  - Primária: `quick_block_ip` (`direction: "ingress"`, TTL padrão `86400` = 24 h).
  - Secundárias: `restrict_port_to_vpn` (atalho para o assistente de regra no editor restringindo a porta SSH/RDP apenas às zonas `vpn`/`management`), `add_suppression`.
- **Escopo e recuperação:** `firewall:brute_force:{target_id}:{src_ip}:{dst_port}` (ou `...:distributed:{dst_port}`). Resolve após `recovery_window_seconds = 600` (10 min) sem novas tentativas.

---

### 3.3. Flood / DDoS (`flood_ddos`)

- **Sinais observados (`FlowWindowSummary.zoneCounters[]` + `topDropSources[]`):**
  - Taxas de pacotes e conexões na janela: `synPps`, `udpPps`, `icmpPps`, `invalidPps`, `newConnsPerSec`, `droppedPps`.
  - Pressão de estado do kernel: `conntrackUsagePct` (`nf_conntrack_count / nf_conntrack_max * 100`).
  - Concentração de origem (`topDropSources[]`): calcula se 1 único `srcIp` responde por `>= 50%` do volume (*single-source flood*) ou se o tráfego está pulverizado em dezenas/centenas de IPs (*DDoS distribuído*).
- **Limiares padrão:**
  - **SYN flood:** `synPps >= 200` (e `synPps >= 5×` média da hora quando houver baseline) sustentado por `20 s` (ou 1 janela completa de 60 s no modo rollup).
  - **UDP flood:** `udpPps >= 1000` vindo de zona `wan` (excluindo tráfego estabelecido de túnel WireGuard conhecido) sustentado por `20 s`.
  - **ICMP flood:** `icmpPps >= 300` sustentado por `20 s`.
  - **INVALID storm:** `invalidPps >= 200` sustentado por `30 s`.
  - **Saturação de conntrack:** `conntrackUsagePct >= 80%` (`warning`) e `>= 92%` (`critical`).
- **Como evitar falsos positivos:**
  - **Testes de enlace do próprio NetMonitor (ADR 015):** consultar se existe `link_tests` em estado `running` envolvendo o `device_id` do alvo — iperf3/btest UDP gera milhares de pps legítimos!
  - **Túnel WireGuard e VPN:** tráfego UDP na porta do `vpn_servers` (`51820/udp`) com estado `ESTABLISHED` não entra na conta de UDP flood (apenas `NEW`/unmatched).
  - **Microbursts curtos:** exigir 2 janelas consecutivas no modo live (ou sustentação via `duration_seconds`), evitando disparo em rajada legítima de 1–2 s (carregamento de CDN, rsync/migração de container ADR 026).
  - **Fallback sem accounting:** mesmo com `nf_conntrack_acct = 0` (`estimatedBytes = true`), o detector continua operando com precisão porque usa taxas de pacotes/conexões (`conntrackUsagePct`, `newConnsPerSec`, contadores `nft` e drops syslog).
- **Severidade:** `warning` no primeiro patamar; **`critical`** quando `conntrackUsagePct >= 92%`, taxa `>= 5×` o limiar configurado, ou correlação com perda de conectividade/latência crítica no mesmo alvo.
- **Ação sugerida:**
  - Se *single-source* (top IP ≥ 50% do volume): `quick_block_ip` (`direction: "ingress"`, TTL padrão `3600` = 1 h ou `86400` = 24 h).
  - Se *distribuído*: `enable_syn_flood_guard` / `apply_rate_limit` (abre o editor do alvo pré-preenchido com `defaults.synFlood = true` ou regra de `rateLimit` na porta/zona sob ataque, passando por dry-run + commit-confirm).
- **Escopo e recuperação:** `firewall:flood:{target_id}:{flood_kind}` (`syn|udp|icmp|invalid|conntrack`). Resolve após 2 janelas consecutivas abaixo de 70% do limiar (histerese explícita de saída para evitar flapping).

---

### 3.4. Conexões para IPs / Países / ASNs Incomuns (`unusual_destination`)

- **Sinais observados (`FlowWindowSummary.egressFlows[]` + `GeoIpEnricher` + `ReputationIndex`):**
  1. **Match em lista de reputação (quando feeds opcionais ativos):** destino externo `dstIp` (ou origem aceita em `wan`) pertence a um prefixo em `ReputationIndex` (C2, botnet, Spamhaus DROP, etc.).
  2. **País bloqueado/monitorado pelo operador:** `country` (ISO-2) listado em `watchedCountries` nas configurações de detecção do alvo/global.
  3. **País ou ASN inédito para o alvo:** `country` ou `asn` nunca observado nos últimos 14 dias naquele `targetId`, com fluxo **aceito** (`verdict: allow | nat`) cruzando para `wan`.
- **Limiares padrão:**
  - Match em reputação (outbound aceito): `>= 1` conexão (imediato).
  - País monitorado (`watchedCountries`): `>= 1` conexão aceita com `>= 64 KiB` ou `>= 3` conexões em 10 min.
  - País/ASN inédito: requer `learning_complete` (`>= 7 dias` de histórico do alvo) **e** (`bytesOut + bytesIn >= 1 MiB` **ou** `connCount >= 5` em 10 min) para o novo país/ASN.
- **Como evitar falsos positivos:**
  - **Período de aprendizado obrigatório (7 dias):** enquanto o alvo não acumula 7 dias de histórico de países/ASNs vistos, o detector **não** alerta sobre "país/ASN inédito" (evita enxurrada no primeiro dia de uso; apenas matches de reputação C2 disparam imediatamente).
  - **Exclusão de endereços não-roteáveis e destinos conhecidos do sistema:** ignorar RFC 1918, CGNAT (`100.64.0.0/10`), loopback, link-local, peers WireGuard, destinos de monitores SaaS (`monitors`) e servidores DNS configurados (`dns_servers`).
  - **Anycast e CDNs globais:** lista embutida (editável via supressão) de ASNs de infraestrutura/CDN globais de baixíssimo sinal de país (ex.: Cloudflare AS13335, Google AS15169, Fastly AS54113, Akamai AS20940, AWS AS16509, Microsoft AS8075, GitHub/GHCR, Debian/Ubuntu mirrors) — uma rota anycast mudando de `US` para `NL` ou `DE` num `apt update` não gera alarme falso!
  - **Sem GeoIP instalado:** quando o banco MMDB opcional não está presente (`capabilities.geoip == false`), o detector degrada graciosamente: desliga a avaliação por país/ASN (mostrando aviso discreto na tela) e continua avaliando reputação por IP/CIDR caso haja feeds ativos.
- **Severidade:** `info`/`warning` para país ou ASN inédito; **`critical`** para conexão outbound aceita com IP de lista de reputação de C2/botnet (Feodo/DROP).
- **Ação sugerida:**
  - `quick_block_ip` (`direction: "egress"`, TTL `86400` = 24 h ou permanente) para o `dstIp`.
  - `add_suppression` ("Confiar neste país/ASN" — 1 clique, grava em `firewall_threat_suppressions`).
  - `filter_traffic` (abre mapa filtrado naquele `dstIp`/país para ver qual host interno originou a conexão).
- **Escopo e recuperação:** `firewall:unusual_dest:{target_id}:rep:{dst_ip}` ou `firewall:unusual_dest:{target_id}:asn:{asn}` ou `...:country:{cc}`. Fecha após 24 h sem nova ocorrência ou ao bloquear/confiar.

---

### 3.5. Desvio de Baseline por Horário (`hourly_baseline_deviation`)

#### Por que evoluir `baseline.rs` + `heatmap.rs` (`get_hourly_pattern`)

No NetMonitor atual existem duas peças complementares:
- `crates/nucleo/src/services/alerts/baseline.rs` calcula média ($\mu$), desvio padrão ($\sigma$) e Z-Score ($z$) sobre `monitor_results_hourly` numa janela plana de 7 dias — **sem separar hora do dia** (trata 03h e 14h como a mesma distribuição).
- `crates/nucleo/src/services/monitoring/heatmap.rs` (`calculate_hourly_heatmap_in`) e a ferramenta IA `get_hourly_pattern` (`crates/nucleo/src/services/ai_tools/analysis.rs`) já agregam métricas por **hora do dia (0..23)** respeitando o fuso horário (`zone`).

No firewall, o tráfego tem sazonalidade fortíssima (horário comercial vs. madrugada, dia útil vs. fim de semana). Comparar 500 MiB/h às 03h da manhã com a média geral de 24 h esconderia uma exfiltração de dados; já comparar 14h com a média geral dispararia falso positivo todo dia útil.

#### Modelo Estatístico Estratificado (`detection/hourly_baseline.rs`)

Consome a tabela compartilhada `firewall_traffic_hourly` (definida em `monitoramento_trafego.md`, retenção mínima de 31 dias — análoga a `monitor_results_hourly`).

Para cada tupla **`(target_id, metric, day_kind, local_hour)`**, onde:
- `metric` ∈ `{ bytes_out, bytes_in, new_conns, dropped_conns }`,
- `day_kind` ∈ `{ weekday (seg–sex), weekend (sáb–dom) }`,
- `local_hour` ∈ `0..23` no fuso horário da instalação/site (nunca UTC fixo para o cálculo de padrão comercial, reutilizando a lógica de `day_start`/fuso do `heatmap.rs`),

o módulo calcula sobre os últimos **28 dias fechados** (excluindo a hora em curso, exatamente como `baseline.rs` comenta para não contaminar a referência com a própria anomalia):

1. **Mediana ($M$)** dos buckets daquele slot `(day_kind, local_hour)`.
2. **Desvio absoluto mediano escalado ($\text{MAD}_s = 1{,}4826 \times \text{median}(|x_i - M|)$)** — resistente a um único dia de backup ou incidente passado, ao contrário do $\sigma$ clássico.
3. **Piso de variância mínimo** (mesmo princípio de `MIN_LATENCY_VARIANCE_FLOOR_MS` em `baseline.rs`):
   - `bytes_out` / `bytes_in`: piso = `max(2 MiB/h, 0.15 × M)`
   - `new_conns` / `dropped_conns`: piso = `max(100/h, 0.15 × M)`
4. **Z-Score robusto:**
   $$z_{\text{robusto}} = \frac{x_{\text{atual}} - M}{\max(\text{MAD}_s, \text{piso})}$$
   (comparando a taxa dos últimos 15 min projetada por hora ou a hora parcial acumulada em `firewall_traffic_1m` contra o slot horário).

- **Limiares padrão:**
  - Amostras mínimas no slot: `MIN_SAME_HOUR_SAMPLES = 4` (ao menos 4 dias úteis ou 2 fins de semana anteriores naquela mesma hora — enquanto não atingir, o slot fica em `learning` e não dispara).
  - Condição composta (todas precisam valer juntas, sustentadas por `15 min`):
    - `z_robusto >= 3.5`
    - `ratio = atual / max(M, 1) >= 3.0` (ao menos 3× o normal daquele horário)
    - **Piso absoluto mínimo de relevância:** `bytes_out` / `bytes_in` ≥ `25 MiB` na janela de 15 min (≈ `100 MiB/h`) **ou** `new_conns` ≥ `1.000` em 15 min **ou** `dropped_conns` ≥ `2.000` em 15 min.
- **Como evitar falsos positivos:**
  - **Backups e rotinas do próprio NetMonitor:** se houver job ativo em `database_backups` ou `docker_transfers` (ADR 013/026) ou janela de manutenção agendada para aquele site/dispositivo naquela hora, o desvio de volume é anotado como explicado (`explainedByMaintenanceOrBackup`) e não abre alerta — analogamente à saturação de WAN em `alerts/adaptive_latency.rs`!
  - **Mediana + MAD em vez de média:** um único pico pontual da semana passada não destrói a sensibilidade da semana atual.
  - **Separação dia útil vs. fim de semana:** evita falsos positivos na segunda-feira de manhã após 2 dias de sábado/domingo ociosos.
  - **Cache em `ThreatDetectionMemory`:** TTL de 1 h, chave `(target_id, day_kind, local_hour)`, teto de 2.048 entradas, invalidado por `IdKeyedMemories::invalidate`.
- **Severidade:** `warning` por padrão; **`critical`** quando `metric == bytes_out` em horário de baixa atividade histórica (`M < 20 MiB/h`, ex.: madrugada) com `z_robusto >= 5.0` e `>= 100 MiB` transferidos (forte indício de exfiltração).
- **Ação sugerida:**
  - Primária: `filter_traffic` (abre mapa/histórico na janela anômala destacando os top talkers e destinos externos).
  - Condicional: se 1 único destino externo (`dstIp`) concentrar `>= 70%` do tráfego anômalo, oferecer também `quick_block_ip` (`direction: "egress"`, TTL `3600` = 1 h).
  - Secundária: `add_suppression` ("Tráfego esperado neste horário", com opção de silenciar slot `(day_kind, hour)`).
- **Escopo e recuperação:** `firewall:baseline:{target_id}:{metric}:{hour}`. Fecha quando 2 ciclos consecutivos (10 min) retornam abaixo de `z_robusto < 2.5`.

---

### 3.6. Novo Serviço Exposto (`new_exposed_service`)

- **Sinais observados (duas fontes complementares):**
  1. **Análise de configuração (`ObservedState.exposedWanPorts`):** toda porta/faixa `(proto, port)` aceita de uma zona com `role == wan` (regras `Input` com `action: accept` ou `NatRule::PortForward`) que não consta como `approved` em `firewall_known_services` para aquele `target_id`.
  2. **Análise de tráfego real (`FlowWindowSummary.inboundAcceptedPorts[]`):** toda porta local `(proto, port)` recebendo conexões efetivamente aceitas vindas da zona `wan` — detecta exposições que passaram por fora do ruleset gerenciado (ex.: container Docker publicado com `-p 0.0.0.0:5432:5432` na chain `DOCKER` antes da intervenção do operador).
- **Limiares padrão:**
  - Via `ObservedState`: `>= 1` porta nova não aprovada na zona `wan`.
  - Via `inboundAcceptedPorts[]`: `>= 3` conexões externas aceitas em `300 s` (5 min) numa porta não aprovada.
- **Como evitar falsos positivos:**
  - **Bootstrap no onboarding:** ao cadastrar um alvo (`firewall_targets`) e rodar o primeiro `inspect`, todas as portas já expostas são registradas automaticamente em `firewall_known_services` com `source = "imported"` e `status = "approved"`, exibindo um resumo único ao operador sem disparar chuva de alertas.
  - **Regras criadas pelo próprio NetMonitor:** quando o operador cria e confirma uma regra `accept` de `wan` ou `PortForward` pelo editor do NetMonitor (revisão aprovada), o serviço já grava a porta em `firewall_known_services` (`source = "manual"`, `status = "approved"`) na confirmação do commit — não gera alerta redundante pelo que ele acabou de aprovar!
  - **Portas de infraestrutura gerenciada:** porta UDP do servidor WireGuard cadastrado (`vpn_servers`) é reconhecida automaticamente.
  - **Sem portas efêmeras:** o filtro considera apenas conexões iniciadas a partir de `wan` (`ct state new` / `inboundAcceptedPorts[]`), nunca tráfego de retorno `established,related`.
- **Severidade:**
  - `warning` para portas web/padrão (`80`, `443`, `8080`, `8443`, `51820`).
  - **`critical`** para portas administrativas ou de banco/infraestrutura sensível: `22` (SSH), `23` (Telnet), `3389` (RDP), `445` (SMB), `5432` (PostgreSQL), `3306` (MySQL), `6379` (Redis), `27017` (MongoDB), `9200` (Elasticsearch), `2375`/`2376` (Docker daemon), **`8291` (MikroTik WinBox)**, **`8728`/`8729` (MikroTik API / API-SSL)**, `161` (SNMP).
  - **Nota MikroTik:** `ObservedState.exposedWanPorts` no RouterOS considera tanto regras `chain=input action=accept` na interface list `WAN` quanto redirecionamentos `chain=dstnat action=dst-nat` e serviços ativos em `/ip/service` alcançáveis pela borda.
- **Ação sugerida:**
  - `approve_exposed_service` ("Reconhecer serviço como esperado" — 1 clique, exige `admin`, grava em `firewall_known_services` e resolve o alerta).
  - `block_exposed_port` ("Bloquear porta na WAN" — abre o editor com regra `drop` na zona `wan` pré-preenchida para dry-run + commit-confirm).
- **Escopo e recuperação:** `firewall:exposed:{target_id}:{proto}:{port}`. Resolve automaticamente quando a porta é aprovada em `firewall_known_services` ou deixa de aparecer no próximo `ObservedState` + 15 min sem `inboundAcceptedPorts[]`.

---

### 3.7. Regra Alterada Fora do Sistema (`config_drift`)

- **Sinais observados:**
  - Rotina periódica no líder (`firewall_drift_check`, cadência padrão de `300 s` = 5 min; também disparada após `inspect` manual) executa `FirewallDriver::inspect(&target)` e compara `ObservedState.stateHash` com `activeRevision.stateHash`, além de verificar `ObservedState.unmanagedDetected` (ex.: `ufw`/`firewalld` reativado ou regras inseridas manualmente na tabela `inet netmonitor_fw` ou no `/etc/config/firewall`).
  - **Enriquecimento por syslog:** consulta em `ThreatDetectionMemory` se houve evento recente (±10 min) capturado pelo `SyslogObserver` compatível com `log_config_changed`, execução de `uci`/`nft`/`iptables` ou alterações do RouterOS (`system,info`: `firewall filter rule (added|changed|removed|moved) by (?P<user>\S+)` / `address list entry changed`) no mesmo `device_id`, anexando usuário/linha à evidência.
- **Limiares padrão:**
  - **2 leituras divergentes consecutivas** (ou 1 leitura após 30 s de reconfirmação imediata) enquanto o alvo **não** está em transação ativa (`status != applying && status != pending_confirm`).
- **Como evitar falsos positivos:**
  - **Hash canônico imune a ruído:** conforme alinhado em `drivers.md`, `stateHash` é calculado sobre o ruleset gerenciado normalizado **excluindo** contadores de pacotes/bytes, handles internos voláteis do `nft`, elementos efêmeros dos sets dinâmicos (`nm_quick_block_{in,out}_{v4,v6}` no Debian, `nm_qb_{in,out}_{v4,v6}` no OpenWrt e `list=nm-quick-block` / `list=nm-quick-block-egress` no RouterOS) e entradas dinâmicas criadas pelo próprio RouterOS (`D` em `/ip/firewall/filter` de FastTrack/IPsec). Assim, bloqueios de 1 clique e tráfego normal **nunca** disparam drift falso!
  - **Escopo parcial gerenciado no MikroTik (`supportsPartialManagedScope = true`):** como o driver RouterOS só gerencia regras marcadas com `comment="nm:..."` para conviver com regras manuais criadas pelo operador no WinBox, o drift compara o subconjunto `nm:*` e verifica se alguma regra manual foi inserida **acima** do `ManagementGuard` ou quebrando a ordem relativa das regras `nm:*` (sinalizando `mikrotik_unmanaged_rules_present` sem gerar alarme falso para regras manuais isoladas abaixo do escopo gerenciado).
  - **Supressão durante `Apply` / `CommitConfirm`:** enquanto `firewall_targets.status` for `applying` ou `pending_confirm` (ou nos 30 s seguintes a um `confirm`/`rollback`), o verificador de drift aguarda.
  - **Reconfirmação contra reload transitório:** no OpenWrt, um reload do `fw4` causado por subida de interface PPPoE/DHCP leva 1–3 s; exigir reconfirmação após 30 s evita falso alarme por leitura no meio do reload.
  - **Atualização de estado do alvo:** ao confirmar drift, atualiza `firewall_targets.status = "drift"` e publica `firewall:target_updated`.
- **Severidade:** `warning` para alterações comuns (regra adicionada/editada/removida fora do NetMonitor); **`critical`** se `driftDiff` indicar:
  - remoção ou afrouxamento do `managementGuard`,
  - mudança de política padrão `input` de `drop`/`reject` para `accept`,
  - remoção da tabela `inet netmonitor_fw` inteira.
- **Ação sugerida:**
  - `review_drift` ("Revisar divergência" — abre a tela de diff lado a lado com duas ações explícitas, ambas exigindo `admin`):
    1. **Reaplicar revisão do NetMonitor** (passa por dry-run + commit-confirm).
    2. **Importar alterações externas como nova revisão** (atualiza a baseline canônica com auditoria).
- **Escopo e recuperação:** `firewall:drift:{target_id}` (com `refreshes_open_alert() = true`, para manter o resumo do diff atualizado caso novas alterações externas ocorram enquanto o alerta está aberto). Fecha automaticamente na hora assim que `ObservedState.stateHash == activeRevision.stateHash`.

---

### 3.8. Saída Suspeita / Beaconing (`suspicious_egress_beacon`)

- **Sinais observados (`FlowWindowSummary.egressFlows[]`):**
  - Para cada tupla outbound externa **`(targetId, srcIp, dstIp, dstPort, proto)`** (onde `dstIp` é público / zona `wan`), `ThreatDetectionMemory.beacon_tracker` mantém um anel circular dos últimos **24 instantes de novas conexões** (`seenTimestamps`, janela máxima de 2 h) e estatísticas de tamanho (`bytesOut` por conexão).
  - **Algoritmo puro de pontuação (`detection/detectors/beaconing.rs`, inspirado no método RITA/Zeek simplificado para baixo custo em Rust):**
    1. Descarta rajadas sub-janela (`Δt < 2 s`, típicas de múltiplas requisições paralelas de navegador/API).
    2. Exige ao menos `N >= 10` intervalos válidos distribuídos por `>= 30 min`, com mediana $M_{\Delta t} \in [10\,\text{s},\; 3600\,\text{s}]$.
    3. **Regularidade temporal ($S_{\text{tempo}}$):** calcula o coeficiente de variação robusto dos intervalos:
       $$CV_r = \frac{1{,}4826 \times \text{MAD}(\Delta t)}{M_{\Delta t}}, \qquad S_{\text{tempo}} = \max(0,\; 1 - CV_r / 0{,}25)$$
       (beacons C2 com jitter de 0–15% produzem $CV_r \le 0{,}15 \Rightarrow S_{\text{tempo}} \ge 0{,}40$, chegando a `1.0` quando estritamente periódico).
    4. **Regularidade de payload ($S_{\text{bytes}}$):** calcula $CV_{\text{bytes}}$ sobre `bytesOut` das amostras. Beacons C2 tendem a enviar payloads pequenos e uniformes (`median(bytesOut) <= 64 KiB` e `CV_bytes <= 0.25`).
    5. **Raridade do destino ($S_{\text{dest}}$):** `1.0` se `dstIp` está em `ReputationIndex`; `0.7` se ASN/país é incomum ou 1 único host interno fala com ele; `0.1` se pertence a ASN/CDN amplamente contactado pela rede.
    6. **Score composto:**
       $$\text{beaconScore} = 0{,}50 \cdot S_{\text{tempo}} + 0{,}25 \cdot S_{\text{bytes}} + 0{,}25 \cdot S_{\text{dest}}$$
- **Limiares padrão:**
  - `N >= 10` intervalos em `>= 30 min`, `CV_r <= 0.15`, `CV_bytes <= 0.25` e **`beaconScore >= 0.80`**.
- **Como evitar falsos positivos (crítico para usabilidade):**
  - **Allowlist nativa de tráfego periódico legítimo (embutida e automática):**
    - Protocolos/portas inerentemente periódicos: `53/udp,tcp` (DNS), `123/udp` (NTP), `853/tcp` (DoT), porta configurada do WireGuard (`vpn_servers`), `67/68` (DHCP).
    - **Destinos da própria central NetMonitor:** IP/porta da central (heartbeats do `netmonitor-agent`!), alvos cadastrados em `monitors` (checagens HTTP/TCP/ping!), `dns_servers`, webhooks/Telegram/Discord de `notification_channels` e endpoints configurados de provedores de IA/GitHub/Registry.
  - **Fator de prevalência na rede:** se `>= 3` hosts internos distintos fazem o mesmo padrão periódico para o mesmo `dstIp:dstPort` (ex.: telemetria do SO, atualização de antivírus, Apple/Google Push), o peso $S_{\text{dest}}$ cai para `0.1` (impedindo score ≥ 0.80 sem reputação negativa).
  - **Botão "Marcar como comunicação legítima" (1 clique):** cria supressão `match_type = "beacon_tuple"` (`{srcIp}->{dstIp}:{dstPort}`) em `firewall_threat_suppressions`.
- **Severidade:** `warning` para `0.80 <= beaconScore < 0.90`; **`critical`** se `beaconScore >= 0.90` **ou** se `dstIp` também casar com feed de reputação C2/botnet.
- **Ação sugerida:**
  - Primária: `quick_block_ip` (`direction: "egress"`, bloqueando saída para `dstIp`, TTL padrão `86400` = 24 h ou permanente).
  - Secundárias: `filter_traffic` (inspecionar todas as conexões do host interno `srcIp` suspeito), `add_suppression` ("Comunicação legítima").
- **Escopo e recuperação:** `firewall:beacon:{target_id}:{src_ip}:{dst_ip}:{dst_port}`. Resolve automaticamente após `7200 s` (2 h) sem novo pulso ou após bloqueio/supressão.

---

## 4. Listas de Reputação Opcionais (Threat Intelligence Local)

As listas de reputação seguem rigorosamente o mesmo padrão operacional já validado no NetMonitor para `oui_vendors` (registro IEEE) e banco OSV do registry (ADR 022): **100% opcionais, baixadas periodicamente pela central em segundo plano, consultadas em memória (zero E/S no caminho quente), fora do backup de configuração e *fail-open* em ambientes sem internet**.

### Catálogo Curado de Feeds

Todos começam **desativados** (`enabled = false`) até o administrador ligar os desejados em **Configurações → Firewall → Listas de Reputação** (ou no assistente inicial do módulo Firewall):

| `slug` | Nome | Tipo (`kind`) | Cadência | Falso positivo | Uso recomendado |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `spamhaus_drop` | Spamhaus DROP + DROPv6 | `botnet_hijack` | 24 h | Muito baixo | Bloco curado de redes sequestradas/spammers; seguro inclusive como `AddressGroup` dinâmico. |
| `firehol_level1` | FireHOL Level 1 | `attackers` | 12 h | Baixo | Agregação curada de atacantes ativos; excelente amplificador de severidade em `port_scan`/`brute_force`. |
| `abusech_feodo` | Abuse.ch Feodo Tracker | `c2_botnet` | 6 h | Muito baixo | IPs ativos de comando e controle (C2) de botnets; eleva `unusual_destination` e `beaconing` para `critical`. |
| `et_compromised` | Emerging Threats Compromised | `compromised` | 24 h | Baixo–médio | Hosts conhecidos como comprometidos. |
| `tor_exit_nodes` | Nós de saída Tor | `anonymizer` | 12 h | Contextual | Apenas sinalização informativa / contexto em `brute_force` e `unusual_destination`; nunca sugerido para bloqueio cego. |

### Segurança e Desempenho da Sincronização (`detection/reputation/`)

1. **Anti-SSRF e fontes confiáveis:** os feeds do catálogo usam URLs fixas HTTPS em código (`feeds.rs`). Caso o administrador adicione uma URL customizada (apenas `admin`), a URL passa pela validação de destino público (rejeitando loopback, RFC 1918, link-local e metadados de nuvem, reutilizando `TrustedProxies::private_networks()` de `core/src/shared/client_addr.rs`), limite de tamanho de resposta (`<= 10 MiB`), limite de `<= 250.000` prefixos totais e timeout de `15 s` por feed.
2. **Cache condicional:** envia `If-None-Match` (`etag`) e `If-Modified-Since`; `304 Not Modified` não reprocessa nem reescreve o banco.
3. **Execução apenas no líder (ADR 025):** rotina `firewall_reputation_sync` roda só no processo líder; após atualizar `firewall_reputation_entries` em transação `begin_write`, publica `Notice::ReputationReloaded` (nova variante em `netmonitor_core::events::Notice`, entregue via `LISTEN`/`NOTIFY` no PostgreSQL e *no-op* em SQLite) para que os demais processos da central recarreguem o `ReputationIndex` em memória imediatamente.
4. **Estrutura de lookup em memória (`ReputationIndex`):** dois vetores ordenados de intervalos (ou radix-trie IPv4 + IPv6 via `ip_network_table` / `ipnet`), trocados atomicamente sob `Arc<RwLock<Arc<ReputationIndex>>>`. Custo de lookup: `< 200 ns` por IP, zero alocação por consulta.
5. **Reuso no modelo canônico:** um feed ativo pode opcionalmente ser vinculado como `AddressGroup` (`isDynamicBlocklist = true` no ADR 036) caso o operador queira bloqueá-lo proativamente na borda — sempre por escolha explícita, nunca automático.

---

## 5. Integração com o Motor de Alertas, Canais, SSE e IA

### 5.1. Novos Campos em `crates/core/src/alerts/fields.rs`

Acrescentados ao vocabulário único (`ALERT_FIELDS`) para que regras customizadas, catálogo e UI falem exatamente a mesma língua:

| Constante Rust | Chave JSON (`camelCase`) | Tipo | Descrição |
| :--- | :--- | :--- | :--- |
| `FIREWALL_THREAT_KIND` | `firewallThreatKind` | `string` | Um dos 8 `threatKind` (`port_scan`, `brute_force`, etc.). |
| `FIREWALL_THREAT_SCORE` | `firewallThreatScore` | `f64` | Pontuação normalizada `0.0–1.0` (ou `0–100`) da confiança/gravidade. |
| `FIREWALL_SCAN_PORTS` | `firewallScanPorts` | `i64` | Portas distintas sondadas (ou alvos no sweep). |
| `FIREWALL_BRUTE_ATTEMPTS` | `firewallBruteAttempts` | `i64` | Tentativas falhas / conexões curtas na janela. |
| `FIREWALL_FLOOD_PPS` | `firewallFloodPps` | `f64` | Taxa observada em pacotes/s do tipo de flood. |
| `FIREWALL_CONNTRACK_PCT` | `firewallConntrackPct` | `f64` | Ocupação percentual da tabela `conntrack`. |
| `FIREWALL_BASELINE_Z_SCORE` | `firewallBaselineZScore` | `f64` | Z-Score robusto em relação ao slot horário `(day_kind, hour)`. |
| `FIREWALL_EXPOSED_PORT` | `firewallExposedPort` | `i64` | Porta exposta detectada na zona `wan`. |
| `FIREWALL_DRIFT_CHANGES` | `firewallDriftChanges` | `i64` | Quantidade de itens divergentes no `driftDiff`. |
| `FIREWALL_BEACON_SCORE` | `firewallBeaconScore` | `f64` | Score de periodicidade de beaconing (`0.0–1.0`). |
| `FIREWALL_REPUTATION_HIT` | `firewallReputationHit` | `bool` | `true` quando o IP casou com feed de reputação ativo. |

### 5.2. `AlertScopeKey` e Proteção contra Explosão de Cardinalidade

Novos helpers em `netmonitor_core::alerts::contracts::AlertScopeKey`:

- `firewall_port_scan(target_id, src_ip)` → `"firewall:port_scan:{target_id}:{src_ip}"` (ou `"firewall:port_scan:fleet:{src_ip}"`)
- `firewall_brute_force(target_id, src_ip, port)` → `"firewall:brute_force:{target_id}:{src_ip}:{port}"`
- `firewall_flood(target_id, kind)` → `"firewall:flood:{target_id}:{kind}"`
- `firewall_unusual_dest(target_id, dim, value)` → `"firewall:unusual_dest:{target_id}:{dim}:{value}"`
- `firewall_hourly_baseline(target_id, metric, hour)` → `"firewall:baseline:{target_id}:{metric}:{hour}"`
- `firewall_exposed_service(target_id, proto, port)` → `"firewall:exposed:{target_id}:{proto}:{port}"`
- `firewall_config_drift(target_id)` → `"firewall:drift:{target_id}"`
- `firewall_beacon(target_id, src_ip, dst_ip, port)` → `"firewall:beacon:{target_id}:{src_ip}:{dst_ip}:{port}"`

**Guarda de colapso distribuído (`distributed_collapse_guard`):** sob um ataque DDoS com milhares de IPs botnet fazendo varredura ou força bruta no mesmo alvo, abrir um alerta por `src_ip` inundaria `alert_events` e os canais de notificação. Ao atingir **`MAX_PER_IP_OPEN_ALERTS_PER_TARGET = 10`** alertas abertos do mesmo `threatKind` num alvo, o `DetectionEngine` para de abrir novos escopos individuais e agrega os demais no escopo `firewall:{kind}:{target_id}:distributed` (com `refresh_open = true`, atualizando a contagem de IPs únicos e top-10 origens).

### 5.3. Catálogo (`templates.rs`) e Provisionamento Único (`catalog/once.rs`)

- Nova variante **`AlertCategory::Firewall`** em `crates/nucleo/src/services/alerts/catalog/templates.rs`:
  - `id() = "firewall"`, `label() = "Firewall e segurança"`, `area() = Area::Core`.
- Nova constante **`FIREWALL_KEYS: [&str; 8]`** e função **`catalog::once::ensure_firewall_defaults`** (marcador `alerts.firewall_defaults_applied` em `system_settings`), chamada automaticamente ao cadastrar o **primeiro** alvo em `firewall_targets` — seguindo exatamente o padrão de `ensure_wifi_watch` e `ensure_image_vulnerabilities` (se o operador apagar uma regra de propósito, ela nunca ressuscita!).

| `key` (template) | Condição padrão | `severity` | `duration` | `recovery` | `flap` | `cooldown` | `inhibit_parent` |
| :--- | :--- | :--- | :-: | :-: | :-: | :-: | :-: |
| `fw_port_scan` | `firewallScanPorts >= 15` | `warning` | `0 s` | `300 s` | `5 / 900 s` | `900 s` | `false` |
| `fw_brute_force` | `firewallBruteAttempts >= 10` | `warning` | `0 s` | `600 s` | `5 / 900 s` | `900 s` | `false` |
| `fw_flood_ddos` | `firewallFloodPps >= 200` | `critical` | `20 s` | `180 s` | `5 / 900 s` | `900 s` | `false` |
| `fw_unusual_destination` | `firewallThreatKind == "unusual_destination"` | `warning` | `0 s` | `0 s` | `0` | `900 s` | `false` |
| `fw_hourly_baseline` | `firewallBaselineZScore >= 3.5` | `warning` | `900 s` | `600 s` | `5 / 900 s` | `900 s` | `false` |
| `fw_new_exposed_service` | `firewallExposedPort >= 1` | `warning` | `0 s` | `0 s` | `0` | `900 s` | `false` |
| `fw_config_drift` | `firewallDriftChanges >= 1` | `warning` | `0 s` | `0 s` | `0` | `900 s` | `false` |
| `fw_egress_beacon` | `firewallBeaconScore >= 0.80` | `warning` | `0 s` | `600 s` | `5 / 900 s` | `900 s` | `false` |

> **Nota sobre `inhibit_when_parent_down: false`:** exatamente como nas categorias `Interfaces`, `Equipamento`, `Vpn` e `Vulnerabilidades` em `templates.rs`, ameaças de firewall descrevem o estado do próprio servidor/roteador — um pai em alerta não explica um ataque nem uma alteração de regra nele.
>
> **Nota sobre severidade dinâmica (ex.: `warning` → `critical`):** como a regra em `alert_rules` define a severidade base, detectores que possuem dois níveis de gravidade (ex.: `brute_force` com sucesso pós-rajada, `unusual_destination` com C2/reputação, `new_exposed_service` em porta sensível, `config_drift` quebrando `managementGuard`) publicam `firewallThreatScore >= 0.9` / `firewallReputationHit = true`; opcionalmente o operador pode criar uma segunda regra `critical` filtrando `firewallThreatScore >= 0.9` ou `firewallReputationHit == true`, mantendo 100% da política no motor de regras (`manager.rs`) sem *hardcode*!

### 5.4. Contrato JSON de `alert_events.data`, SSE e `AlertActionContribution` (para `@ux`)

Todo alerta produzido por `FirewallThreatDataset` grava `data` em `camelCase` (`tests/conventions/camel_case.rs`), permitindo que o cartão em `/alerts` e o painel de alertas em `/firewall` renderizem evidências e botões de 1 clique sem nenhuma requisição HTTP extra:

```json
{
  "eventType": "firewall_threat",
  "sourceLabel": "Firewall · Segurança",
  "closesWhen": "Fecha sozinho após 5 min sem novas varreduras desta origem ou ao bloquear o IP.",
  "problemKind": "firewall_threat",
  "threatKind": "port_scan",
  "targetId": 4,
  "targetName": "srv-edge-01",
  "sourceIp": "198.51.100.42",
  "destIp": "203.0.113.10",
  "destPort": 22,
  "proto": "tcp",
  "country": "RU",
  "asn": 64512,
  "asnOrg": "Example Transit",
  "reputationFeed": "firehol_level1",
  "mitigatedByBlockId": null,
  "evidence": {
    "distinctPorts": 28,
    "samplePorts": [22, 23, 80, 443, 3389, 5432, 8080],
    "windowSeconds": 60,
    "mode": "vertical_syn",
    "score": 0.92
  },
  "suggestedActions": [
    {
      "kind": "quick_block_ip",
      "label": "Bloquear IP (24h)",
      "requiresAdmin": true,
      "ip": "198.51.100.42",
      "direction": "ingress",
      "defaultTtlSecs": 86400,
      "ttlOptionsSecs": [3600, 86400, 604800, null],
      "allowFleetApply": false
    },
    {
      "kind": "filter_traffic",
      "label": "Ver no mapa de tráfego",
      "requiresAdmin": false,
      "targetId": 4,
      "filterIp": "198.51.100.42"
    },
    {
      "kind": "add_suppression",
      "label": "Ignorar esta origem",
      "requiresAdmin": true,
      "matchType": "ip",
      "matchValue": "198.51.100.42"
    }
  ]
}
```

**Integração no Frontend (`frontend/lib/areas/`):**
- Registro de `AlertActionContribution` em `ProductArea.core` com `appliesTo: (t) => t.data?['eventType'] == 'firewall_threat'`.
- Os tipos de `suggestedActions[].kind` são um conjunto fechado:
  - `quick_block_ip` (admin) — abre popover compacto com escolha de TTL (`1h`, `24h`, `7d`, `Permanente`) e botão de confirmação.
  - `review_drift` (operator/admin) — navega para `/firewall/rules?target={targetId}&action=drift`.
  - `approve_exposed_service` (admin) — chama `POST /api/firewall/targets/{targetId}/known-services/approve`.
  - `block_exposed_port` / `apply_rate_limit` / `restrict_port_to_vpn` (admin) — abre o editor de regras em `/firewall/rules?target={targetId}&wizard=...` com o assistente já pré-preenchido (passando por dry-run + commit-confirm).
  - `add_suppression` (admin) — chama `POST /api/firewall/suppressions`.
  - `filter_traffic` (todos os papéis) — navega para `/firewall/traffic?target={targetId}&filterIp=...`.

**Eventos SSE (§9):**
- Ciclo de vida durável do alerta: eventos padrão **`alert:triggered`**, **`alert:updated`**, **`alert:resolved`**, **`alert:acknowledged`**, **`alert:silenced`** (já trafegam em `/api/events/stream`).
- Destaque visual imediato na tela/mapa de Firewall: **`firewall:threat_detected`** (`EventBus::publish_ephemeral`, `< 2 KiB`, sem gravar em `event_outbox`), contendo `{ targetId, threatKind, severity, sourceIp?, destIp?, destPort?, alertEventId?, detectedAt }`.
- Atualização de contadores/bloqueios do alvo: **`firewall:target_updated`** (já definido no ADR 036, atualizando `status`, `activeBlocksCount` e `openThreatsCount` em memória sem refetch HTTP).

### 5.5. Integração com Decisor e Assistente IA

- **Triagem pelo Decisor (`crates/assistant/src/decider/decisions/incident_triage.rs`):** funciona automaticamente sobre `alert_events` de firewall, decidindo se gera resumo proativo.
- **Ferramentas em `ToolGroup::Firewall` (alinhadas ao ADR 036 §9):**
  - `get_firewall_threats` (`ToolKind::Passive`, **`external_text() = true`**): lista ameaças ativas/recentes, evidências (incluindo trechos de log/hostnames externos protegidos contra prompt injection), bloqueios rápidos ativos e supressões.
  - `get_firewall_hourly_pattern` (`ToolKind::Passive`, `external_text() = false` — somente agregados numéricos): análoga a `get_hourly_pattern`, devolve o perfil horário por `(day_kind, hour)` de `firewall_traffic_hourly` + gráfico `AiChart` comparando a hora atual com a mediana histórica.
  - `apply_firewall_quick_block` (`ToolKind::DeviceAccess`, **`admin_only`**, **sempre confirmada**, nunca automática/unattended): propõe bloqueio de IP com `direction: ingress | egress` e TTL explícito, exibindo ao operador a confirmação e passando exatamente pela mesma trava anti-lockout da API.

---

## 6. Ação de 1 Clique (`QuickBlock`) e Trava Anti-Lockout

O bloqueio de 1 clique precisa ser **rápido** (O(1) no alvo, sem recompilar o ruleset inteiro nem exigir `commit-confirm` de 60 s) e **impossível de causar lockout**.

```mermaid
sequenceDiagram
    actor Admin as Operador (admin)
    participant UI as Flutter (Alerta / Mapa)
    participant API as POST /api/firewall/targets/{id}/quick-blocks
    participant Guard as AntiLockoutGuard
    participant DB as PostgreSQL / SQLite (begin_write)
    participant Drv as FirewallDriver::quick_block
    participant SSE as EventBus (SSE)

    Admin->>UI: Clica "Bloquear IP" e escolhe TTL (ex.: 24h)
    UI->>API: { ip, direction, ttlSecs, reason, alertEventId }
    API->>API: Verifica Role::can_manage_firewall (admin)
    API->>Guard: Valida IP/CIDR contra endereços protegidos
    alt Colide com gerência / central / VPN / sessão
        Guard-->>API: Err(422 AntiLockoutViolation)
        API-->>UI: 422 { message: "Bloqueio recusado: IP pertence à gerência/sessão atual" }
    else Seguro
        API->>DB: INSERT firewall_quick_blocks (status='applying')
        API->>Drv: quick_block(target, entry) [direction: Ingress | Egress]
        Note over Drv: Debian: FirewallCall::QuickBlock -> nm_quick_block_{in,out}_{v4,v6} (timeout nativo)<br/>OpenWrt: nm_qb_{in,out}_{v4,v6} (nft + loadfile persistente)<br/>MikroTik: /ip(v6)/firewall/address-list list=nm-quick-block(-egress) timeout=1d
        alt Sucesso no alvo
            Drv-->>API: Ok(applied)
            API->>DB: UPDATE status='active' + audit_log + marca alert_events.data.mitigatedByBlockId
            API->>SSE: firewall:target_updated (+ alert:updated)
            API-->>UI: 201 { block }
        else Falha de transporte/execução
            Drv-->>API: Err(driver_error)
            API->>DB: UPDATE status='failed'
            API-->>UI: 502 { message }
        end
    end
```

### Regras da Trava Anti-Lockout (`detection/quick_block.rs`)

Antes de persistir ou despachar qualquer `QuickBlock`, `validate_quick_block_safety` **recusa com HTTP `422`** se o IP/CIDR alvo:
1. Contiver ou intersectar qualquer CIDR do `managementGuard` do alvo (`firewall_revisions` ativa).
2. Contiver o IP do operador que enviou a requisição (`netmonitor_core::shared::client_addr::client_ip(&headers)`).
3. Contiver o endereço da central NetMonitor, dos endpoints configurados dos `probes`/agentes ou a sub-rede/peers do túnel WireGuard (`vpn_servers` / `vpn_peers`).
4. For loopback (`127.0.0.0/8`, `::1/128`), multicast, link-local ou máscara excessivamente ampla (`< /16` em IPv4 ou `< /48` em IPv6 no bloqueio rápido — bloqueios de blocos gigantes exigem o editor de regras com dry-run e commit-confirm).
5. **Defesa em profundidade no alvo (§7):** nos três drivers, a regra/chain `ManagementGuard` (`priority = -1000` em `input` e `management_guard_out` em `output`/`forward` no Debian; `nm-mgmt-guard` + `in-interface="wg-netmonitor" action=accept` no topo de `/ip/firewall/raw` no MikroTik) é avaliada **antes** das regras que consultam os sets/listas de bloqueio rápido ingress e egress (`nm_quick_block_{in,out}_{v4,v6}` no Debian, `nm_qb_{in,out}_{v4,v6}` no OpenWrt e `list="nm-quick-block"` / `list="nm-quick-block-egress"` no MikroTik) — mesmo um erro lógico na central nunca corta o canal WebSocket do agente, o SSH dedicado (ADR 016) nem o túnel WireGuard (`wg-netmonitor`).

### Execução por Alvo, Expiração (`quick_unblock`) e Reconciliação

| Alvo (`DriverKind`) | Estrutura de bloqueio rápido O(1) — Ingress e Egress | Expiração automática no alvo | Persistência após reboot |
| :--- | :--- | :--- | :--- |
| `DebianNftables` | `FirewallCall::QuickBlock { direction: Ingress \| Egress, ... }` fechado no agente (sem `set_name` livre vindo da central): mapeia localmente para `nm_quick_block_in_{v4,v6}` (`saddr` em `input`/`forward`) e `nm_quick_block_out_{v4,v6}` (`daddr` em `output`/`forward`, após `management_guard_out`) com `timeout <N>s` nativo | Sim (kernel `nftables` expira elemento) | Não (reconciliado pela central no `Hello` do agente) |
| `OpenwrtFw4` | Sets `nm_qb_in_{v4,v6}` (`match='src_ip'`) e `nm_qb_out_{v4,v6}` (`match='dest_ip'`, `dest='wan'`) via `nft add element` + `loadfile` persistente para TTL longo/permanente | Sim para timeout em RAM; `reaper` limpa `loadfile` vencido | Sim (via `loadfile`) + reconciliação na central |
| `MikrotikRouterOs` | `/ip/firewall/address-list/add` (e `/ipv6/firewall/address-list/add`) em `list="nm-quick-block"` (ingress, `src-address-list`) e `list="nm-quick-block-egress"` (egress, `dst-address-list`) com `timeout=<N>s` e `comment="nm:qb:<block_id>"`, avaliados em `/ip/firewall/raw` após `nm-mgmt-guard` e `in-interface="wg-netmonitor"` | Sim (entradas com `timeout` nascem dinâmicas `D` e expiram nativamente sem gravar no flash) | Entradas permanentes (sem `timeout`) persistem no flash; entradas dinâmicas com TTL restante são reconciliadas pela central após reboot |

- **Ciclo de vida em `firewall_quick_blocks` (alinhado ao ADR 036 §6):** `status` ∈ `applying | active | revoked | expired | failed`, acompanhado de `target_id`, `ip_or_cidr`, `direction` (`ingress | egress`), `expires_at?`, `reason`, `source_alert_event_id?`, `revoked_at?`, `created_by_user_id`.
- **Desfazer 1 clique:** `DELETE /api/firewall/targets/{id}/quick-blocks/{blockId}` chama `FirewallDriver::quick_unblock` (no Debian via `FirewallCall::QuickBlock` com `action: Remove` e `direction` fechado; no MikroTik via `/ip/firewall/address-list/remove [find comment="nm:qb:<block_id>"]`), marca `status = 'revoked'` e `revoked_at = now` em `firewall_quick_blocks`, registra auditoria e publica `firewall:target_updated`.
- **Expiração automática (`firewall_quick_block_reaper`):** rotina de 60 s no líder marca blocos com `status = 'active'` e `expires_at <= now` como `status = 'expired'` e chama `quick_unblock` apenas nos alvos/entradas sem expiração nativa em kernel (ex.: `loadfile` OpenWrt).
- **Reconciliação após reboot/reconexão:** ao receber reconexão de agente (`Hello`) ou detectar queda de uptime no OpenWrt/MikroTik (via SNMP `sysUpTime`, `log_system_started` ou `inspect`), a central reenvia em lote os `firewall_quick_blocks` com `status = 'active'` (`expires_at IS NULL OR expires_at > now`) com o TTL restante (`expires_at - now`).

---

## 7. Modelo de Dados (PostgreSQL 18 + SQLite) e Memória de Processo

Todas as migrations residem em `backend/crates/firewall/src/migrations/`, registradas em `src/migrator.rs` (nunca editando migrations já publicadas — AGENTS §3), com tipos e índices 100% compatíveis com PostgreSQL 18 e SQLite, nomes de índice explícitos e toda escrita sob `shared::transaction::begin_write`.

### Tabelas Próprias de Detecção (4 das 10 tabelas do ADR 036)

| Tabela | Papel | No backup? | Colunas principais e índices |
| :--- | :--- | :-: | :--- |
| `firewall_known_services` | Inventário de portas expostas aprovadas/ignoradas por alvo (`new_exposed_service`) | **Sim** | `id`, `target_id` (FK `firewall_targets` CASCADE), `proto` (`tcp\|udp`), `port` (`i32`), `status` (`approved\|ignored`), `source` (`imported\|manual`), `notes?`, `approved_by_user_id?`, `first_seen_at`, `created_at`, `updated_at`. Índice único `idx_fw_known_services_target_proto_port (target_id, proto, port)`. |
| `firewall_threat_suppressions` | Exceções anti-falso positivo (IP, CIDR, país, ASN, horário, tupla de beacon) | **Sim** | `id`, `target_id?` (FK `firewall_targets` CASCADE; `NULL` = global), `threat_kind?`, `match_type` (`ip\|cidr\|country\|asn\|service\|beacon_tuple\|hourly_slot`), `match_value`, `reason`, `expires_at?`, `created_by_user_id?`, `created_at`. Índice `idx_fw_suppressions_target_kind (target_id, threat_kind)`. |
| `firewall_reputation_feeds` | Catálogo e estado de sincronização dos feeds opcionais de reputação | **Não** (recriável / estado público; preferências espelhadas em `system_settings`) | `id`, `slug` (único `idx_fw_rep_feeds_slug`), `name`, `url`, `kind`, `enabled`, `is_builtin`, `etag?`, `last_modified?`, `entry_count`, `last_synced_at?`, `last_error?`, `created_at`, `updated_at`. |
| `firewall_reputation_entries` | Prefixos CIDR/IP em cache local (alimenta `ReputationIndex`) | **Não** (como `oui_vendors`, dado público rebaixável) | `id`, `feed_id` (FK `firewall_reputation_feeds` CASCADE), `cidr`, `ip_version` (`4\|6`), `label?`, `updated_at`. Índice `idx_fw_rep_entries_feed_ver (feed_id, ip_version)`. |

**Tabelas reutilizadas dos colegas (zero duplicação):**
- `firewall_targets`, `firewall_revisions`, `firewall_quick_blocks` (`status: applying|active|revoked|expired|failed`, `direction: ingress|egress`, `expires_at?`, `source_alert_event_id?` — ADR 036 §6 / `@arquiteto`)
- `firewall_traffic_1m`, `firewall_rule_hits_1m`, `firewall_traffic_hourly` (`monitoramento_trafego.md` / `@trafego`)
- `alert_rules`, `alert_events`, `notification_outbox`, `system_settings` (`core`/`nucleo`).

### Estado em Memória (`ThreatDetectionMemory` em `FirewallMemory` — ADR 028)

Composto dentro de `FirewallMemory` (instalada no `shared_store` em `src/initializers/process_deps.rs` e registrada em `src/registries.rs::install_id_keyed_memories` como `IdKeyedMemory`, no mesmo idioma de `AlertMemory`):

| Estrutura interna | Chave | Teto rígido de memória | Comportamento no `reset()` |
| :--- | :--- | :--- | :--- |
| `scan_windows` | `(target_id, src_ip)` + `fleet_scan(src_ip)` | 2.048 origens/alvo (LRU + despejo > 120 s) | `clear()` |
| `brute_windows` | `(target_id, src_ip, dst_port)` | 1.024 pares/alvo (despejo > 300 s) | `clear()` |
| `flood_sustained` | `(target_id, flood_kind)` | 8 entradas/alvo | `clear()` |
| `beacon_tracker` | `(target_id, src_ip, dst_ip, dst_port)` | 4.096 tuplas globais, anel de 24 timestamps cada | `clear()` |
| `hourly_baseline_cache` | `(target_id, day_kind, local_hour)` | 2.048 entradas (TTL 1 h, despejo LRU) | `clear()` |
| `known_geo_asn_cache` | `target_id` → `HashSet<Country\|Asn>` | 256 alvos (TTL 1 h) | `clear()` |
| `drift_confirm_state` | `target_id` → última leitura divergente | 1 entrada/alvo | `clear()` |
| `distributed_collapse_guard` | `(target_id, threat_kind)` → `HashSet<scope_key>` | Teto de 10 individuais/alvo | `clear()` |

---

## 8. Riscos, Limitações e Alternativas Descartadas

### Alternativas Descartadas

| Alternativa avaliada | Motivo do descarte |
| :--- | :--- |
| **IPS autônomo (bloqueio automático sem operador por padrão)** | Um atacante pode forjar pacotes UDP/ICMP com IP de origem de um DNS público, gateway ou cliente crítico e induzir auto-DoS; um pico de CDN legítimo derrubaria produção. O modelo seguro é **detecção + ação de 1 clique com TTL + trava anti-lockout**. |
| **Tabela e motor de alertas próprios (`firewall_alerts`)** | Viola DRY (§11) e fragmenta a experiência: duplicaria silêncio, reconhecimento, flapping, cooldown, digest, canais de notificação, Central de Alertas e ferramentas da IA. `AlertDataset` entrega tudo pronto. |
| **Consulta de reputação/GeoIP por API externa em tempo real (AbuseIPDB, VirusTotal, IPinfo)** | Introduz latência no caminho quente, quebra em ambientes sem internet, vaza endereços da rede privada para terceiros e esbarra em cotas pagas. MMDB local (`geoip.rs`) + feeds baixados em segundo plano resolvem em `< 200 ns` e preservam privacidade. |
| **Reaproveitar a baseline plana de 7 dias (`baseline.rs`) para tráfego de firewall** | Sem estratificação por hora do dia e dia útil/fim de semana, a média plana mascara exfiltração na madrugada e gera falsos positivos diários em horário de pico. |
| **DPI / captura de pacotes (Suricata, Zeek, libpcap) no agente/OpenWrt** | Inviável em roteadores OpenWrt de 128–256 MB RAM, exige `CAP_NET_RAW` + CPU intensiva e foge da arquitetura leve do `netmonitor-agent`. Metadados de conntrack + contadores `nft` + syslog entregam os 8 detectores com fração do custo. |
| **Depender de `nf_conntrack_timestamp=1` no kernel do alvo para beaconing** | Desabilitado por padrão em muitos kernels Debian e imagens OpenWrt; exigir `sysctl` quebraria hosts com `Permission::FirewallRead`. Anotar o instante de aparecimento do 5-tuple no coletor funciona out-of-the-box. |

### Riscos Residuais e Mitigações

- **Spoofing de IP em UDP/ICMP:** atacantes podem forjar `srcIp` em pacotes sem handshake. *Mitigação:* em `flood_ddos` UDP/ICMP, a ação primária recomendada é `apply_rate_limit` na zona/porta em vez de bloquear 1 IP arbitrário; em `port_scan`, priorizar TCP/SYN e exigir confirmação de padrão.
- **Syslog atrás de NAT do Docker (ADR 008):** quando o syslog chega mascarado pelo gateway bridge (`172.17.0.1`), o IP de origem do pacote UDP não é o do roteador, mas o IP do atacante **dentro da mensagem** (`Failed password ... from X.X.X.X`, `SRC=X.X.X.X` do prefixo `NM_FW`) permanece intacto; o `SyslogObserver` resolve o `device_id` já tratado por `syslog/nat.rs`.
- **Relógio dessincronizado (clock skew) entre central e agentes:** janelas de `FlowWindowSummary` e timestamps de `FirewallDropEvent` são normalizados pela central usando o `receivedAt` (ou offset estimado no `Hello`) para evitar que eventos de um servidor atrasado sejam descartados como expirados.
- **Falta de log de drop no alvo:** se o operador desabilitar log nas regras `drop` do firewall, `FirewallDropEvent` fica vazio. *Mitigação:* `port_scan`, `brute_force` e `flood_ddos` continuam funcionando via `FlowWindowSummary` (conntrack + contadores `nft`) e `SyslogObserver` (sshd/dropbear), e a tela de diagnóstico informa que habilitar log com `limit rate` na regra `drop` padrão aumenta a precisão.
- **FastTrack no MikroTik RouterOS (`routeros_fasttrack_detected`):** conexões marcadas com `action=fasttrack-connection` pulam parte das chains `filter` e dos seus contadores no RouterOS. *Mitigação:* (1) a regra de `nm-quick-block` entra em `/ip/firewall/raw` (ou antes da regra `fasttrack-connection`) para continuar bloqueando instantaneamente; (2) a detecção de volume/beaconing/baseline continua recebendo fluxos de `/ip/firewall/connection` e, quando habilitado, de `/ip/traffic-flow` (NetFlow/IPFIX — `monitoramento_trafego.md`), exibindo aviso claro de diagnóstico quando FastTrack estiver ativo.
- **Envenenamento gradual de baseline:** se um malware começar lento e crescer 5% por semana, pode deslocar a mediana de 28 dias. *Mitigação:* `beaconing` e `unusual_destination` são independentes da baseline de volume e capturam tráfego C2 lento/periódico mesmo sem pico de banda.

---

## 9. Estratégia de Testes

Seguindo `AGENTS.md §4` e `ADR 028`:

1. **Testes unitários puros por detector (`#[cfg(test)] mod tests` em cada `detectors/*.rs`):**
   - Instante `now: DateTime<Utc>` injetado em todos os cenários — **zero `sleep`**, **zero `#[serial]`**.
   - Para cada um dos 8 detectores: caso positivo no limiar exato, caso logo abaixo do limiar, recuperação/auto-resolução e **bateria de falsos positivos** (varredura do próprio NetMonitor, pacote `ACK/RST` tardio em porta efêmera, teste de enlace `link_tests` ativo, NTP/DNS/WireGuard/heartbeats no beaconing, janela `pending_confirm` no drift, período de aprendizado < 7 dias em país/ASN novo, backup agendado na baseline horária, regras manuais fora do escopo `nm:*` no MikroTik).
   - Parser de syslog RouterOS (`login failure ... via winbox|ssh|api`, `user ... logged in`, `firewall filter rule changed by`, `NM_FW:` com tópico `firewall,info` e formato cru sem `bsd-syslog=yes`).
   - Teste da guarda de colapso distribuído: 25 IPs atacando o mesmo alvo produzem no máximo 10 alertas individuais + 1 alerta `distributed`.
2. **Testes da trava anti-lockout (`detection/quick_block.rs`):**
   - Prova que `validate_quick_block_safety` recusa com `422` o IP da sessão (`client_ip`), CIDRs do `managementGuard`, IP da central, faixa VPN, loopback e prefixos amplos demais (`0.0.0.0/0`, `10.0.0.0/8`).
3. **Testes de integração com SQLite em memória (`backend/tests/requests/firewall_detection.rs`):**
   - Fluxo completo: `FirewallThreatDataset` → `alerts::manager::evaluate` → `alert_events` + `notification_outbox` + dedup + `AlertStatus::Recovering`/`Resolved`.
   - `catalog::once::ensure_firewall_defaults`: aplica 1 vez, não ressuscita regra deletada pelo usuário.
   - `IdKeyedMemories::invalidate`: prova que `ThreatDetectionMemory` é zerada ao restaurar backup ou apagar dados.
   - Paridade SQLite/PostgreSQL das 4 migrations novas e escrita sob `begin_write`.
4. **Testes do `ReputationIndex`:**
   - Lookup IPv4/IPv6 em prefixos sobrepostos, parser tolerante a comentários/linhas inválidas de Spamhaus/FireHOL, validação anti-SSRF em URL customizada e degradação *fail-open* sem internet.
