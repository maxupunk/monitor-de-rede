# Firewall Multi-Servidor — Documentação de Projeto

Consolidação técnica da frente de **Firewall multi-servidor** do NetMonitor,
cobrindo **servidores Debian/Linux (`nftables`)**, **roteadores OpenWrt
(`fw4`/`uci`)** e **roteadores MikroTik (`RouterOS`)** sob um único modelo
canônico, com monitoramento animado de tráfego, modo básico e avançado,
proteção anti-lockout e detecção de ameaças com resposta em 1 clique.

> **Status:** Aceito (2026-12-30) — em implementação na branch `dev` (F0–F5
> completos; F6 coberta por testes simulados ponta a ponta, aguardando
> equipamentos reais do usuário).

---

## Mapa dos Documentos

| Documento | Dono | O que especifica |
| :--- | :--- | :--- |
| [ADR 036 — Firewall multi-servidor](../adr/036-firewall-multi-servidor.md) | Arquitetura | Crate `crates/firewall` (`Area::Core`), transporte por alvo (§7), `CanonicalRuleset`, porta hexagonal `FirewallDriver`, defesa anti-lockout em 5 camadas, catálogo de 10 tabelas PG 18 + SQLite, API HTTP, SSE, papéis (ADR 019) e ferramentas IA. |
| [drivers.md](drivers.md) | Drivers | Tradução campo a campo para `DebianNftables`, `OpenwrtFw4` e `MikrotikRouterOs`, `DriverCapabilities`, `DriverDiagnosticCode`, convivência com Docker/`ufw`/`firewalld`/FastTrack, importação pura, `commit-confirm` com watchdog local, bloqueio rápido ingress/egress e snapshots `insta`. |
| [monitoramento_trafego.md](monitoramento_trafego.md) | Tráfego & Tempo Real | Coleta multi-alvo (`conntrack`, contadores de regra, syslog `< 200 ms` via `SyslogObserver`, Traffic Flow NetFlow/IPFIX opt-in), agregação pura, `GeoIpEnricher` MMDB offline, contrato SSE (`Interests::FIREWALL_TRAFFIC`, frames `<= 6 KiB`), 3 tabelas de telemetria e orçamento de recursos. |
| [deteccao_ameacas.md](deteccao_ameacas.md) | Detecção & Alertas | 8 detectores puros (`port_scan`, `brute_force`, `flood_ddos`, `unusual_destination`, `hourly_baseline_deviation`, `new_exposed_service`, `config_drift`, `suspicious_egress_beacon`), feeds opcionais de reputação, integração `AlertDataset` em `alert_events` e ação de 1 clique com trava anti-lockout dupla. |
| [ux.md](ux.md) | UX & Frontend Flutter | Navegação em `ProductArea.core`, visão geral multi-servidor, mapa/Sankey animado 60 fps (`CustomPainter` + modo tabela acessível + `disableAnimationsOf`), editores Básico e Avançado sem `if (driver == ...)`, prévia/diff + `CommitConfirmBanner` (imune a clock skew, zero `Timer.periodic`), matriz de estados e catálogo DRY. |

---

## Resumo Executivo dos Alvos

| Dimensão | Debian / Linux (`debian_nftables`) | OpenWrt ≥ 22.03 (`openwrt_fw4`) | MikroTik (`mikrotik_routeros`) |
| :--- | :--- | :--- | :--- |
| **`TargetKind`** | `linux_agent` (`probe_id`) | `openwrt_device` (`device_id`) | `mikrotik_device` (`device_id`) |
| **Transporte (§7)** | `netmonitor-agent` WSS de saída (`PROTOCOL_VERSION` 15, `Command::Firewall` + `Command::SetFirewallLive`, `Permission::FirewallRead` / `Permission::Firewall` fora do padrão; binário systemd `CAP_NET_ADMIN` ou container `network_mode: host` opt-in) | `DeviceAccess::exec_ssh` (`DeviceTransport`, chave SSH `ed25519` dedicada + TOFU no Dropbear, ADR 016; direto ou via `Command::DeviceIo`) | `DeviceAccess::exec_ssh` (`DeviceTransport`, usuário `netmonitor` + chave `ed25519` dedicada + TOFU, ADR 016; RouterOS 6.x sob demanda via sessão `ask`; sem senha no banco) |
| **Escopo gerenciado** | Tabela isolada `inet netmonitor_fw` (preserva Docker e WireGuard; nunca `flush ruleset` global) | Seções nomeadas `nm_*` em `/etc/config/firewall` (preserva `vpn_netmonitor` e `include`) | Itens marcados `comment="nm:*"` em `/ip` e `/ipv6/firewall/*` + `/interface/list` (preserva regras manuais e FastTrack do Winbox) |
| **Dry-run** | Nativo (`nft -c -f`) | Nativo (`uci batch` + `fw4 check` + `fw4 print`) | Validação estática + conferência remota de pré-requisitos (`supportsDryRunNative = false`) |
| **Aplicação e rollback local** | Atômica (`nft -f`) + watchdog local no agente | Atômica (`fw4 reload`) + `ubus uci apply` / watchdog POSIX | Troca ordenada (`nm-next` → `nm:` com âncora/`move destination=0`) + watchdog de 2 pulsos em `/system/scheduler` (`start-time=now`) |
| **Quick-block O(1) ingress + egress** | Sets `nm_quick_block_{in,out}_{v4,v6}` com `timeout` nativo (`QuickBlockDirection` fechado) | `nm_qb_{in,out}_{v4,v6}` + `loadfile` persistente | `/ip` e `/ipv6/firewall/address-list` `nm-quick-block` / `nm-quick-block-egress` com `timeout` nativo + drop em `raw` após `nm-mgmt-guard` |
| **Fontes de tráfego** | `conntrack` + contadores `nft -j` + syslog (`2 s` live / `60 s` `Body::Delivery`) | `/proc/net/nf_conntrack` + `nft -j` + `nlbwmon` + syslog (`5 s` live / `60 s` líder) | `/ip/firewall/connection` + `print stats` + syslog (`5 s` live / `60 s` líder) + **Traffic Flow NetFlow/IPFIX** opt-in na central |

---

## Contratos Compartilhados (Fonte Única)

- **Crate e dependências:** `backend/crates/firewall` (`netmonitor-firewall`) depende apenas de `netmonitor-core` e `agent-protocol` (`PERMITIDAS` em `backend/tests/conventions/architecture.rs`).
- **Extensões pontuais no `core`:** `DeviceAccess::exec_ssh` (por `device_id`, separando interativo de rotinas 24/7), `SyslogObserver` (hook O(1) em `syslog/ingest.rs`), `Interests::FIREWALL_TRAFFIC = "firewall_traffic"`, `Notice::InterestActive`, `Notice::ReputationReloaded`, `Role::can_manage_firewall` (`Admin`), `ResourceType::{FirewallTarget, FirewallRevision, FirewallQuickBlock}`, `AlertCategory::Firewall`, `ToolGroup::Firewall` e promoção de `escape_uci`/`escape_routeros`/`split_terse_tokens` para `netmonitor_core::shared`.
- **Memória de processo (ADR 028):** `FirewallMemory` única (compondo `FirewallTrafficMemory`, `ThreatDetectionMemory` e `DriftCooldown`) registrada em `registries::install_id_keyed_memories` (zero `static` de domínio).
- **10 tabelas em `crates/firewall/src/migrations/` (PG 18 + SQLite, `begin_write`, sem FK circular):**
  - *Configuração (no backup):* `firewall_targets`, `firewall_revisions`, `firewall_quick_blocks`, `firewall_known_services`, `firewall_threat_suppressions`.
  - *Telemetria (fora do backup, `RetentionJob`):* `firewall_traffic_1m`, `firewall_rule_hits_1m`, `firewall_traffic_hourly`.
  - *Reputação opcional (fora do backup, como `oui_vendors`):* `firewall_reputation_feeds`, `firewall_reputation_entries`.
- **SSE global (`/api/events/stream`, zero polling):** `firewall:snapshot`, `firewall:target_updated`, `firewall:apply_progress` (com `remainingSecs` + `serverNow`), `firewall:traffic_snapshot` (chave `firewall-traffic-<targetId>`), `firewall:traffic_frame` (efêmero `<= 6 KiB`), `firewall:threat_detected` (efêmero só para destaque visual; alertas duráveis vivem em `alert_events` via `AlertDataset` com `eventType: "firewall_threat"`).
- **Prefixos padronizados nos 3 drivers:** `comment "nm:<rule_uuid>"` (contadores) e `NM_FW:<rule8>:<verdict> ` com rate limit (drops via syslog).

---

## Plano de Implementação (Fases F0–F6)

Detalhado como checklist executável em [`docs/roadmap.md`](../roadmap.md):

1. **F0 — Fundação do crate, contratos do `core`, migrations e `agent-protocol` v15:** cria `crates/firewall`, extensões do `core`, protocolo 15 com `Permission::FirewallRead`/`Firewall`, 10 tabelas PG+SQLite e modelo canônico (`ts-rs`).
2. **F1 — Drivers puros + testes snapshot `insta` (`DebianNftables`, `OpenwrtFw4`, `MikrotikRouterOs`):** compiladores, `ManagementGuard`, parsers de importação, diff/hash de drift e runtime do agente (`nft` sem shell + validação estrutural + watchdog local).
3. **F2 — Orquestração, API HTTP, `commit-confirm` e Quick-Block anti-lockout:** serviços de alvo/revisão/plano/apply/confirm/rollback, trava anti-lockout dupla (422 + alvo), SSE de estado e auditoria.
4. **F3 — Coleta de tráfego e visualização animada:** `SyslogObserver`, coletor compartilhado sob `Interests::FIREWALL_TRAFFIC`, `GeoIpEnricher` MMDB offline, rollups `1m`/`hourly`, receptor opcional NetFlow/IPFIX na central e mapa animado Flutter (`CustomPainter` + modo tabela).
5. **F4 — Detecção de ameaças 24/7 e listas de reputação:** os 8 detectores puros, `AlertDataset` + `AlertCategory::Firewall`, `AlertActionContribution` de 1 clique, feeds opcionais de reputação e ferramentas IA (`ToolGroup::Firewall`).
6. **F5 — Interface completa Flutter (Básico, Avançado, Revisões e Integrações):** visão geral multi-alvo, assistentes/presets, tabela avançada + `CodeViewer` com diff, banner `CommitConfirmBanner`, aba em `/devices/:id`, widget `firewall_summary` e integração desacoplada com VPN.
7. **F6 — Validação ponta a ponta em equipamentos reais e endurecimento:** testes contra Debian (`nftables` + Docker + UFW), OpenWrt 24.10 (`fw4`) e MikroTik RouterOS CHR 7.x (incluindo corte simulado provando rollback autônomo).

---

## Decisões Validadas pelo Usuário (2026-12-30)

1. **Área no menu:** **`Area::Core`** (disponível em "só Servidores" e "só Rede", preservando as 4 áreas do ADR 017).
2. **Papel para mutações e bloqueio rápido:** **somente `admin`** (`Role::can_manage_firewall`), inclusive `quick_block`; `operator` fica restrito a simulação/dry-run e triagem de alertas.
3. **GeoIP DB-IP Lite e Feeds Públicos Básicos:** **ligados por padrão** (sincronização no líder, anti-SSRF, *fail-open* offline, atribuição DB-IP CC BY 4.0 na UI e chave para desligar).
4. **Receptor UDP de Traffic Flow (NetFlow/IPFIX):** incluído nesta entrega, implementado após a coleta básica da F3.
5. **Mobile (`< 600 px`) em Tráfego ao vivo:** abre por padrão no modo **Tabela** (com alternância para o Mapa).
