# Firewall Multi-Servidor — Especificação dos Drivers (`Debian nftables`, `OpenWrt fw4/uci` e `MikroTik RouterOS`)

> **Fase:** Projeto técnico (complemento operacional do [ADR 036](../adr/036-firewall-multi-servidor.md)).  
> **Crate dono:** `backend/crates/firewall` (`netmonitor-firewall`), dependendo apenas de `netmonitor-core` e `agent-protocol` ([ADR 017](../adr/017-arquitetura-modular.md)).  
> **Alvos cobertos nesta versão:**
> 1. **Debian / Linux** com `nftables` nativo (`DriverKind::DebianNftables`, `TargetKind::LinuxAgent`);
> 2. **OpenWrt ≥ 22.03** com `fw4` / UCI (`DriverKind::OpenwrtFw4`, `TargetKind::OpenwrtDevice`);
> 3. **MikroTik RouterOS** v7+ (com suporte limitado/sob demanda em v6.43+) (`DriverKind::MikrotikRouterOs`, `TargetKind::MikrotikDevice`).

---

## 1. Propósito, fronteiras e reaproveitamento

O núcleo de domínio do firewall edita, valida e versiona apenas um **modelo canônico** (`CanonicalRuleset`). Toda idiossincrasia de plataforma vive isolada atrás da porta hexagonal `FirewallDriver` (`backend/crates/firewall/src/driver/mod.rs`), no mesmo espírito do [ADR 009](../adr/009-device-adapters.md) (`DeviceAdapter`) e do [ADR 028](../adr/028-hexagonal-onde-sim-onde-nao.md) (decisão pura separada da E/S, instante `now` recebido como parâmetro).

### 1.1 Fronteiras invioláveis (`AGENTS.md §7` e `§9`)

1. **A API central nunca executa `nft`, `iptables`, `ufw` nem comandos privilegiados locais:**
   - **Debian/Linux (`DriverKind::DebianNftables`)**: toda E/S no host passa pelo `netmonitor-agent` via enum fechado `Command::Firewall { call: FirewallCall }` e `Command::SetFirewallLive` em `backend/crates/agent-protocol/src/protocol.rs` (**`PROTOCOL_VERSION` 14 → 15**), sob duas novas permissões **fora do padrão** de `AGENT_ALLOW` (`backend/crates/agent-protocol/src/policy.rs`):
     - `Permission::FirewallRead` (`"firewall_read"`): leitura, inspeção, dry-run, contadores e telemetria;
     - `Permission::Firewall` (`"firewall"`): mutações (`Apply`, `Confirm`, `Rollback`, `QuickBlock`), que implica automaticamente `FirewallRead` em `Policy::from_permissions`.
     O agente **só disca para fora**, não abre porta e invoca `Command::new("nft")` diretamente (**sem shell**).
   - **OpenWrt (`DriverKind::OpenwrtFw4`)** e **MikroTik (`DriverKind::MikrotikRouterOs`)**: toda E/S passa por `DeviceAccess::exec_ssh` (trait no `core`, implementado por `crates/network` sobre `DeviceTransport` / `DeviceIoCall::SshExec`), reaproveitando a chave SSH `ed25519` dedicada com `PinnedHostKey` (TOFU, [ADR 016](../adr/016-acesso-dedicado-por-chave.md)), direto da central ou via agente remoto (`Command::DeviceIo`, permissão `device_io`). Ambos os drivers são compilados em **Rust nativo** (não são scripts Rhai) e testados com `FakeTransport`.
2. **Política local do agente é soberana:** a central lê `Hello.policy` apenas para exibir `no_permission` na UI; o agente valida `Policy::allows(...)` a cada `Request` e ainda aplica validação estrutural local no script `nft`.
3. **Nenhuma senha de equipamento vai ao banco, à tela ou à IA (`AGENTS.md §7` e ADR 016):** em OpenWrt e MikroTik, a operação contínua (drift, expiração, bloqueio rápido) usa exclusivamente a chave SSH dedicada (`SecretStorage::Key`).
4. **Zero polling no frontend (`AGENTS.md §9`):** drift, estado do alvo e progresso de aplicação/rollback chegam exclusivamente pelo stream SSE compartilhado (`/api/events/stream`) em `firewall:target_updated` e `firewall:apply_progress`.

### 1.2 O que reaproveitamos do código existente (DRY)

| Peça existente | Caminho no repositório | Como é reaproveitada pelos drivers |
| :--- | :--- | :--- |
| Contrato de fio e política local do agente | `backend/crates/agent-protocol/src/protocol.rs`, `backend/crates/agent-protocol/src/policy.rs` | Adiciona `Command::Firewall`, `Command::SetFirewallLive`, `Permission::FirewallRead` e `Permission::Firewall`; reaproveita `Envelope`, prazos e `RemoteError`. |
| Transporte SSH / agente + `FakeTransport` | `backend/crates/network/src/plugins/transport/mod.rs`, `agent.rs`, `local.rs`, `fake.rs` | `OpenwrtFw4Driver` e `MikrotikRouterOsDriver` usam `DeviceAccess::exec_ssh` sobre `DeviceTransport` (sem abrir cliente SSH novo nem duplicar TOFU). |
| Acesso dedicado Dropbear (OpenWrt) e usuário `netmonitor` (MikroTik) | `backend/crates/network/src/plugins/dedicated_access/openwrt.rs`, `dedicated_access/mikrotik.rs` | Mesma chave `ed25519` + fingerprint fixado; no MikroTik, o grupo `netmonitor` já possui `policy="ssh,read,write,test,policy,sensitive"`, suficiente para firewall e scheduler; reaproveita a detecção textual de erro (`Mikrotik::failure`, já que o RouterOS retorna `exit_code = 0` em erros!). |
| Escape UCI e RouterOS | `backend/crates/vpn/src/shell_escape.rs` (`escape_uci`, `escape_routeros`, `strip_controls`) | **Promover para `netmonitor_core::shared::shell_escape`** (reexportado em `crates/vpn`) para uso único entre `crates/vpn` e `crates/firewall`. |
| Seções UCI nomeadas e scripts RouterOS idempotentes | `backend/crates/vpn/src/profiles/openwrt.rs` (`wg_nm`, `vpn_netmonitor`), `profiles/mikrotik.rs` (`TAG`, `move ... destination=0`) | Mesmo princípio de nomes/tags determinísticos (`nm_*` / `comment="nm:..."`), preservando regras da área VPN (`vpn_netmonitor`, `NetMonitor ICMP/SNMP`). |
| Coleta delimitada, bridges Docker e parser `terse` RouterOS | `backend/crates/network/src/topology/fdb/openwrt_adapter.rs` (`===SECAO===`, `is_container_bridge_name`), `fdb/mikrotik_adapter.rs` (`split_terse_tokens`, `print terse without-paging`) | Mesmo formato de coleta única delimitada, reutilização da heurística de bridges Docker e do tokenizador `terse` (promover helpers puros para `core::shared`). |
| Capacidades declaradas pela API | `backend/crates/core/src/devices/adapters/contract.rs` ([ADR 009](../adr/009-device-adapters.md)) | `DriverCapabilities` via `ts-rs` impede `if (driver == ...)` espalhado no frontend Flutter. |
| Snapshots `insta` para artefatos textuais | `backend/crates/vpn/src/profiles/{openwrt,mikrotik}.rs` e `dedicated_access/snapshots/` | Mesma disciplina de testes snapshot (`AGENTS.md §4`) para `.nft`, `uci batch` e `.rsc`. |

---

## 2. Contrato da porta hexagonal `FirewallDriver`

A camada de drivers divide estritamente o **núcleo puro** (compilação, parsing, importação, diff e hash — sem rede, sem relógio global) da **borda de E/S** (agente ou roteador).

```mermaid
flowchart LR
    Model["CanonicalRuleset + CompileContext (now, targetMeta)"] --> Compile["FirewallDriver::compile (puro)"]
    Compile --> Plan["ApplyPlan (changes, warnings, blockers, renderedArtifacts)"]
    Plan --> DryRun["FirewallDriver::dry_run (nft -c -f / fw4 check / estático RouterOS)"]
    DryRun --> Apply["FirewallDriver::apply (baseStateHash + watchdog local)"]
    Apply --> Confirm["FirewallDriver::confirm (persiste / limpa watchdog)"]
    Apply -. "timeout sem confirm" .-> AutoRB["Rollback automático local no alvo"]
    Inspect["FirewallDriver::inspect (E/S)"] --> Parse["parse_observed (puro)"]
    Parse --> Observed["ObservedState (stateHash, driftDiff, exposedWanPorts, counters)"]
    Observed --> Import["import_ruleset (puro) → ImportReport"]
```

### 2.1 Assinatura proposta (`backend/crates/firewall/src/driver/mod.rs`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DriverKind {
    DebianNftables,
    OpenwrtFw4,
    MikrotikRouterOs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ArtifactFormat {
    Nftables,
    UciBatch,
    NftablesCompiled, // saída opcional de `fw4 print` no dry-run do OpenWrt
    RouterosScript,
}

/// Capacidades declaradas do driver (a UI lê estas flags em vez de checar `driverKind`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DriverCapabilities {
    pub supports_ipv6: bool,
    pub supports_zones: bool,
    pub supports_logical_networks: bool,       // true no OpenWrt (UCI network); false Debian/MikroTik
    pub supports_nat_port_forward: bool,
    pub supports_nat_reflection: bool,         // nativo OpenWrt; emulado Debian e MikroTik
    pub supports_snat_masquerade: bool,
    pub supports_rate_limit: bool,
    pub supports_schedule: bool,
    pub supports_schedule_custom_tz: bool,     // false nos 3 (horário do dispositivo ou UTC)
    pub supports_mac_match: bool,              // input/forward apenas (nunca output)
    pub supports_geoip_country: bool,          // expansão em set/ipset/address-list via MMDB central
    pub supports_dynamic_quick_block: bool,    // O(1) nos 3 (nft element / ipset / address-list timeout)
    pub supports_commit_confirm: bool,         // watchdog local nos 3 alvos
    pub supports_dry_run_native: bool,         // true Debian/OpenWrt; false MikroTik (validação estática)
    pub supports_atomic_commit: bool,          // true Debian/OpenWrt; false MikroTik (troca ordenada)
    pub supports_partial_managed_scope: bool,  // true nos 3 (inet netmonitor_fw / nm_* / comment "nm:")
    pub supports_rule_counters: bool,          // true nos 3 (nft -j / print terse bytes/packets)
    pub supports_conntrack_stream: bool,       // true nos 3 (conntrack / nf_conntrack / /ip/firewall/connection)
    pub supports_coexistence_modes: bool,      // true no Debian (Docker/UFW/firewalld)
    pub supports_traffic_flow_export: bool,    // true no MikroTik (/ip/traffic-flow NetFlow/IPFIX)
    pub artifact_format: ArtifactFormat,
}

/// Contexto determinístico injetado na compilação pura (ADR 028: sem Utc::now() interno).
#[derive(Debug, Clone)]
pub struct CompileContext {
    pub now: DateTime<Utc>,
    pub target_meta: TargetEnvironmentMeta,
    pub observed: Option<ObservedState>,
    pub previous_rendered: Option<String>,
    pub coexistence_mode: CoexistenceMode,
    /// Prefixos GeoIP expandidos pela central (ISO-2 -> (Vec<Ipv4Net>, Vec<Ipv6Net>))
    /// quando o ruleset referencia AddressEntry::Country.
    pub resolved_geoip: BTreeMap<String, ResolvedCountryPrefixes>,
}

#[async_trait]
pub trait FirewallDriver: Send + Sync {
    fn kind(&self) -> DriverKind;
    fn capabilities(&self) -> DriverCapabilities;

    // ── Núcleo puro (testável sem rede, sem banco, sem relógio global) ──────────
    fn compile(
        &self,
        desired: &CanonicalRuleset,
        ctx: &CompileContext,
    ) -> AppResult<ApplyPlan>;

    fn parse_observed(&self, raw: &RawObservedSnapshot) -> AppResult<ObservedState>;

    fn import_ruleset(
        &self,
        observed: &ObservedState,
        options: &ImportOptions,
    ) -> AppResult<ImportReport>;

    // ── Borda de E/S (agente remoto ou DeviceAccess::exec_ssh) ──────────────────
    /// Coleta o snapshot bruto no alvo e delega para `parse_observed` (puro).
    async fn inspect(&self, target: &TargetHandle) -> AppResult<ObservedState>;
    async fn dry_run(&self, target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult>;
    async fn apply(
        &self,
        target: &TargetHandle,
        plan: &ApplyPlan,
        mode: ApplyMode,
    ) -> AppResult<ApplyReceipt>;
    async fn confirm(&self, target: &TargetHandle, transaction_id: Uuid) -> AppResult<()>;
    async fn rollback(&self, target: &TargetHandle, transaction_id: Uuid) -> AppResult<()>;
    async fn quick_block(
        &self,
        target: &TargetHandle,
        entry: &QuickBlockEntry,
    ) -> AppResult<QuickBlockReceipt>;
    async fn quick_unblock(
        &self,
        target: &TargetHandle,
        reference: &QuickBlockRef,
    ) -> AppResult<()>;
}
```

### 2.2 Convenções transversais compartilhadas com `@trafego`, `@deteccao` e `@ux`

- **Prefixo de log unificado nos 3 alvos:** toda regra com `log.enabled == true` (e drops padrão logados) emite exatamente `NM_FW:<rule8>:<verdict> ` (ex.: `NM_FW:a1b2c3d4:drop `, `NM_FW:dflt0000:drop `, `NM_FW:qblock00:drop `), sempre protegido por rate-limit (padrão `30/minute`, burst `10`) para evitar log flood/DoS de syslog. O `SyslogObserver` (`crates/firewall/src/traffic/`) parseia esse mesmo prefixo vindo de Debian, OpenWrt ou MikroTik.
- **Correlação de contadores → `ruleId`:**
  - **Debian:** `counter comment "nm:<rule_uuid>"`.
  - **OpenWrt:** seção `nm_r_<rule8>` + `option name 'nm:<rule8> <label>'` (`fw4` gera `counter comment "!fw4: nm:<rule8> <label>"`).
  - **MikroTik:** `comment="nm:<rule_uuid>"` (lido em `/ip/firewall/.../print terse without-paging` junto de `bytes=` e `packets=`).
- **`ObservedState` rico:** expõe `stateHash`, `driftDiff: Option<Vec<SemanticChange>>`, `exposedWanPorts: Vec<ExposedServicePort>`, `ruleCounters`, `activeQuickBlocks` e `unmanagedDetected`.
- **`RenderedArtifact` com diff:** cada artefato carrega `{ format, filename, content, unifiedDiff? }` para exibição direta na aba avançada (`docs/firewall/ux.md`).

---

## 3. Tabela de mapeamento campo a campo (Canônico → Debian ↔ OpenWrt ↔ MikroTik)

Convenções:
- `<slug>`: identificador sanitizado (`[a-z0-9_]{1,24}`, colisão resolvida com hash de 4 hex).
- `<rule8>`: primeiros 8 dígitos hexadecimais de `rule.id` (UUID v4).
- Escapes obrigatórios: `escape_uci` (OpenWrt), `escape_routeros` (MikroTik) e validação estrita de identificadores/comentários `nft` (Debian).

### 3.1 `defaults` (`DefaultPolicies`)

| Campo canônico | Debian (`table inet netmonitor_fw`) | OpenWrt (`fw4` — `config defaults`) | MikroTik (`RouterOS` — `/ip` & `/ipv6/firewall/filter`) |
| :--- | :--- | :--- | :--- |
| `input` (`accept\|drop\|reject`) | `chain input { ... policy <drop\|accept>; }` (+ regra terminal `reject` se `reject`) | `option input 'ACCEPT\|DROP\|REJECT'` | RouterOS não tem `policy=drop` na chain (padrão implícito é `accept`): emite regra terminal `chain=input action=drop\|reject comment="nm:default:input"` (se `accept`, omitida). |
| `output` | `chain output { ... policy <drop\|accept>; }` | `option output 'ACCEPT\|DROP\|REJECT'` | Regra terminal `chain=output action=drop\|reject comment="nm:default:output"`. |
| `forward` | `chain forward { ... policy <drop\|accept>; }` (Docker: ver §4.2) | `option forward 'ACCEPT\|DROP\|REJECT'` | Regra terminal `chain=forward action=drop\|reject comment="nm:default:forward"`. |
| `synFloodProtection` | `tcp flags & (fin\|syn\|rst\|ack) == syn limit rate over 25/second burst 50 packets drop` | `option synflood_protect '1'` (`25/s`, burst `50`) | Em `/ip/firewall/filter` (ou `raw`): `protocol=tcp tcp-flags=syn connection-state=new limit=25/1s,50:packet action=accept` seguido de `drop` (em subchain `nm-syn-flood` via `action=jump`). |
| `dropInvalid` | `ct state invalid counter drop` | `option drop_invalid '1'` | `chain=input/forward connection-state=invalid action=drop comment="nm:default:drop_invalid"`. |
| `allowEstablishedRelated` | `ct state established,related accept` | Nativo do `fw4` (sempre ligado; se `false`, aviso `openwrt_established_always_on`) | `chain=input/forward connection-state=established,related,untracked action=accept comment="nm:default:established"`. |
| `allowLoopback` | `iifname "lo" accept` / `oifname "lo" accept` | Nativo do `fw4` (sempre ligado; se `false`, aviso `openwrt_loopback_always_on`) | Implícito no RouterOS (tráfego local não passa por `input`/`output` de interface externa; se `false`, aviso `Info`). |
| `ipv6Enabled` | Família `inet` já cobre v4+v6; se `false`, omite regras `ipv6`-only | `option disable_ipv6 '0'\|'1'` | Controla emissão da árvore paralela `/ipv6/firewall/*`. Se `/ipv6/settings get disable-ipv6` for `yes` no roteador, emite `routeros_ipv6_disabled` e omite `/ipv6/firewall`. |

### 3.2 `zones` (`FirewallZone`) e `zoneForwardings` (`ZoneForwarding`)

| Campo canônico | Debian (`nftables`) | OpenWrt (`fw4` — `config zone 'nm_z_<slug>'`) | MikroTik (`RouterOS` — `/interface/list`) |
| :--- | :--- | :--- | :--- |
| `id` / `name` | Subchains `zone_<slug>_{in,fwd,out}` | Seção `nm_z_<slug>`, `option name '<slug>'` (≤ 15 chars) | `/interface/list/add name="nm-z-<slug>" comment="nm:zone:<slug>"` (ou adota lista `WAN`/`LAN` existente se importada). |
| `interfaces` (`Vec<String>`) | `iifname { "eth0", ... } jump zone_<slug>_in` | `add_list device '<iface>'` | `/interface/list/member/add list="nm-z-<slug>" interface="<iface>" comment="nm:zone:<slug>"`. |
| `logicalNetworks` (`Vec<String>`) | Resolve via `targetMeta` se `interfaces` vazio, senão `warning` | `add_list network '<net>'` (`lan`, `wan`, `wg_nm`) | Resolve para interfaces membros se `interfaces` vazio, senão `warning`. |
| `subnets` (`Vec<IpNet>`) | Dispatch por `ip saddr`/`ip6 saddr` | `add_list subnet '<cidr>'` | Se não houver interfaces, cria `/ip/firewall/address-list` (`list="nm-zsub-<slug>"`) e casa por `src-address-list`/`dst-address-list` (+ aviso `Info`). |
| `input`/`output`/`forward` | Veredito terminal em `zone_<slug>_{in,out,fwd}` | `option input/output/forward 'ACCEPT\|DROP\|REJECT'` | Regras `chain=input in-interface-list=nm-z-<slug> action=...` posicionadas após as regras específicas da zona. |
| `masquerade` | `chain postrouting`: `oifname { ... } masquerade` | `option masq '1'` (e `masq6 '1'` opcional) | `/ip/firewall/nat/add chain=srcnat out-interface-list="nm-z-<slug>" action=masquerade comment="nm:zone:<slug>:masq"`. |
| `mssClamping` | `chain forward`: `oifname { ... } tcp flags syn tcp option maxseg size set rt mtu` | `option mtu_fix '1'` | `/ip/firewall/mangle/add chain=forward out-interface-list="nm-z-<slug>" protocol=tcp tcp-flags=syn tcp-mss=1453-65535 action=change-mss new-mss=clamp-to-pmtu passthrough=yes comment="nm:zone:<slug>:mss"`. |
| `zoneForwardings` (`src → dest`) | Em `zone_<src>_fwd`: `oifname { <dest> } accept` | `config forwarding 'nm_f_<hash8>'` (`src`, `dest`) | `/ip/firewall/filter/add chain=forward in-interface-list="nm-z-<src>" out-interface-list="nm-z-<dest>" action=accept comment="nm:fwd:<hash8>"`. |

### 3.3 `addressGroups` (`AddressGroup`) e `serviceGroups` (`ServiceGroup`)

| Campo canônico | Debian (`nftables`) | OpenWrt (`fw4`) | MikroTik (`RouterOS`) |
| :--- | :--- | :--- | :--- |
| `AddressGroup` IPv4 | `set nm_grp_<slug>_v4 { type ipv4_addr; flags interval; auto-merge; }` | `config ipset 'nm_s_<slug>_v4'` (`family='ipv4'`, `match='net'`) | `/ip/firewall/address-list/add list="nm-grp-<slug>" address="<ip\|cidr\|range>" comment="nm:grp:<slug>"`. |
| `AddressGroup` IPv6 | `set nm_grp_<slug>_v6 { type ipv6_addr; flags interval; auto-merge; }` | `config ipset 'nm_s_<slug>_v6'` (`family='ipv6'`, `match='net'`) | `/ipv6/firewall/address-list/add list="nm-grp-<slug>" address="<cidr6>" comment="nm:grp:<slug>"`. |
| `AddressGroup` misto v4+v6 / `Country` (GeoIP) | Desdobrado em `_v4` + `_v6` (`ipset_mixed_family_split`) | Desdobrado em `_v4` + `_v6`; listas > 200 itens vão em `/etc/netmonitor/sets/*.txt` (`loadfile`) | Desdobrado em `/ip/firewall/address-list` + `/ipv6/firewall/address-list`; limite de segurança de entradas por modelo/RAM (aviso `ipset_entry_limit_exceeded`). |
| `AddressGroup` MAC | `set nm_grp_<slug>_mac { type ether_addr; }` | `config ipset` `match='mac'` ou `add_list src_mac` | RouterOS não tem `mac-list` em `/ip/firewall/filter`: expandido em 1 regra por MAC (`src-mac-address=<mac>`, limite razoável + aviso `Info`; bloqueado em `output`). |
| `isDynamicBlocklist` (`quick_block` ingress + egress) | `set nm_quick_block_{in,out}_{v4,v6}` (`flags interval, timeout;`) | `config ipset 'nm_qb_{in,out}_{v4,v6}'` (`match='src_ip'` / `'dest_ip'`, `loadfile`) + `nft add element` | `/ip/firewall/address-list` e `/ipv6/firewall/address-list` com `list="nm-quick-block"` e `list="nm-quick-block-egress"` + `timeout=<ttl>s` nativo! |
| `ServiceGroup` + `icmpTypes` | `set nm_svc_<slug>_tcp` / `_udp`; `icmp type { ... }` | Expandido inline (`proto`, `dest_port`, `icmp_type`); múltiplos protos geram `nm_r_<id>_<i>` | Expandido inline (`protocol=tcp dst-port=80,443,8000-8080`); se misturar `tcp`+`udp` ou múltiplos protos, gera 1 regra por protocolo (`nm:<uuid>:0`, `nm:<uuid>:1`) com aviso `Info`. `icmp-options` para ICMP/ICMPv6. |

### 3.4 `rules` (`FirewallRule`)

| Campo canônico | Debian (`nftables`) | OpenWrt (`fw4`) | MikroTik (`RouterOS`) |
| :--- | :--- | :--- | :--- |
| `id` + `name` | `comment "nm:<rule_uuid>"` | Seção `nm_r_<rule8>`, `option name 'nm:<rule8> <label>'` | `comment="nm:<rule_uuid>"` (nome fica no modelo/UI ou `comment="nm:<rule_uuid> | <label>"` sanitizado com `escape_routeros`). |
| `enabled` | Se `false`, omitida | `option enabled '0'` | `disabled=yes` (mantém visível no Winbox sem efeito no tráfego!). |
| `priority` | Ordenação `(priority ASC, id ASC)` | Ordem das seções no `uci batch` | Ordem garantida na inserção por `place-before` (§6.3). |
| `direction` (`input\|output\|forward`) | Base/subchain `zone_*_{in,out,fwd}` / `output` | `src` / `dest` na `config rule` | `chain=input\|output\|forward`. |
| `srcZone` / `destZone` | `iifname` / `oifname` | `option src` / `option dest` | `in-interface-list="nm-z-<src>"` / `out-interface-list="nm-z-<dest>"`. |
| `src` / `dest` (`negate`) | `ip saddr [@set\|cidr]` (`!=` se `negate`) | `src_ip '[!]cidr'` / `ipset '[!]set src'` | `src-address=[!]cidr` / `src-address-list=[!]nm-grp-<slug>`. |
| `action` (`accept\|drop\|reject`) | `accept` \| `drop` \| `reject with ...` | `ACCEPT` \| `DROP` \| `REJECT` | `action=accept` \| `action=drop` \| `action=reject reject-with=icmp-admin-prohibited` (ou `tcp-reset` para TCP). |
| `rateLimit` | `limit rate <c>/<u\> [burst <n> packets]` | `option limit`, `option limit_burst` | `limit=<rate>,<burst>:packet` (ou `dst-limit` quando por origem). |
| `log` (`enabled`, `rateLimitPerMin`) | **Subchain auxiliar** `log_<verdict>_<rule8>` (`limit rate ... log prefix "NM_FW:<rule8>:<verdict> "; <verdict>`) — evita que `limit` pule o `drop`! | `option log '1'`, `option log_prefix 'NM_FW:<rule8>:<verdict> '`, `option log_limit '<n>/minute'` | No RouterOS `log=yes log-prefix="NM_FW:<rule8>:<verdict> "` na própria regra **não** tem rate-limit independente (se puser `limit=` na regra de drop, o 31º pacote passaria!). Para log com rate-limit seguro, o compilador emite regra `action=log limit=<n>/1m,10:packet log-prefix="NM_FW:<rule8>:<verdict> "` **imediatamente antes** da regra de veredito (`passthrough` implícito no `action=log`!). |
| `schedule` | `meta day { ... } meta hour "..."-"..."` | `weekdays`, `start_time`, `stop_time`, `utc_time` | `time=08:00:00-18:00:00,mon,tue,wed,thu,fri` (sempre no relógio local do roteador — se `utc == true`, emite `Warning` `unsupported_schedule_timezone`; janela que cruza meia-noite é dividida em 2 regras `22:00:00-23:59:59` + `00:00:00-06:00:00`). |
| `expiresAt` | Omitida se `expiresAt <= ctx.now` (`rule_expired_omitted`) | Omitida se `expiresAt <= ctx.now` | Omitida se `expiresAt <= ctx.now` (rotina periódica da central recompila ao vencer). |
| `counterEnabled` | `counter` | Nativo do `fw4` | Nativo em toda regra do RouterOS (contadores `bytes`/`packets` sempre disponíveis, exceto tráfego em FastTrack). |

### 3.5 `natRules` (`NatRule`)

| Variante canônica | Debian (`nftables`) | OpenWrt (`fw4`) | MikroTik (`RouterOS` — `/ip/firewall/nat` e `/ipv6/firewall/nat` v7+) |
| :--- | :--- | :--- | :--- |
| `PortForward` (`reflection`, `destZone`, `srcDip`) | `prerouting`: `dnat ip to <ip>:<port>` + `forward`: `ct status dnat ... accept` + hairpin opcional em `prerouting`/`postrouting` (`nat_reflection_emulated`) | `config redirect 'nm_d_<rule8>'` (`target='DNAT'`, `src`, `dest`, `src_dport`, `dest_ip`, `dest_port`, `src_dip`, `reflection='1\|0'`) | `chain=dstnat in-interface-list="nm-z-<src>" [dst-address=<srcDip>] protocol=<p> dst-port=<ext> action=dst-nat to-addresses=<ip> to-ports=<port>` (+ regra `filter forward connection-nat-state=dstnat action=accept`). Se `reflection=true`: usa `dst-address-type=local` + regra hairpin `chain=srcnat src-address-list="nm-zsub-<dest>" dst-address=<ip> protocol=<p> dst-port=<port> action=masquerade` (`nat_reflection_emulated`). |
| `Masquerade` | `postrouting`: `oifname { ... } [ip saddr ...] masquerade` | `option masq '1'` ou `config nat` (`target='MASQUERADE'`) | `chain=srcnat out-interface-list="nm-z-<out>" [src-address=...] action=masquerade`. |
| `Snat` | `postrouting`: `snat ip to <ip>[:<port>]` | `config nat` (`target='SNAT'`, `snat_ip`, `snat_port`) | `chain=srcnat out-interface-list="nm-z-<out>" src-address=... action=src-nat to-addresses=<ip> [to-ports=<port>]`. |

### 3.6 `managementGuard` (anti-lockout obrigatório, `priority = -1000`)

| Proteção | Debian (`chain management_guard_*`) | OpenWrt (`config rule 'nm_g_*'`) | MikroTik (`/ip/firewall/filter` topo + `address-list=nm-mgmt-guard`) |
| :--- | :--- | :--- | :--- |
| Estabelecidas | `ct state established,related accept` | Nativo do `fw4` | `chain=input connection-state=established,related,untracked action=accept comment="nm:guard:established"` |
| SSH de gerência | `ip saddr { <cidrs> } tcp dport { <ports> } accept` | `config rule 'nm_g_ssh'` (`src='*'`, `src_ip`, `dest_port`, `ACCEPT`) | `/ip/firewall/address-list` `list="nm-mgmt-guard"` + `chain=input src-address-list="nm-mgmt-guard" protocol=tcp dst-port="<ports>" action=accept comment="nm:guard:ssh"` (sempre no topo via âncora por ID interno / `move ... destination=0`) |
| Túnel VPN WireGuard | `iifname { <wg> } accept` | Preserva zona `vpn_netmonitor` (`wg_nm`) | `chain=input in-interface="wg-netmonitor" action=accept comment="nm:guard:vpn"` (preserva túnel do `profiles/mikrotik.rs`) |
| Saída do agente | `output`: `ip daddr <central> tcp dport <port> accept` | N/A | N/A |
| Precedência sobre `quick_block` (ingress e egress) | `jump management_guard_in` roda **antes** de `@nm_quick_block_in_*`; `jump management_guard_out` roda **antes** de `@nm_quick_block_out_*` | `nm_g_*` vêm **antes** de `nm_r_qblock_{in,out}_*` | Em `/ip/firewall/raw` (`prerouting`), **antes** dos drops `nm-quick-block` e `nm-quick-block-egress`, há regras fixas: (1) `in-interface="wg-netmonitor" action=accept` (preserva túnel VPN), (2) `src-address-list="nm-mgmt-guard" action=accept`, (3) `dst-address-list="nm-mgmt-guard" action=accept` (contém central, CIDR VPN e gerência — nunca bloqueia saída de gerência!). |

---

## 4. Driver Debian / Linux (`DebianNftablesDriver`)

Módulo: `backend/crates/firewall/src/drivers/nftables/` (`mod.rs`, `compiler.rs`, `parser.rs`, `coexistence.rs`, `import.rs`, `snapshots/`).

### 4.1 Tabela isolada `table inet netmonitor_fw` (compatível com Debian 11/12/13)

O NetMonitor **nunca** emite `flush ruleset` global. Toda a superfície gerenciada mora em **`table inet netmonitor_fw`**. Para funcionar de forma idempotente e atômica tanto no **Debian 11 (`nft 0.9.8`)** quanto no **Debian 12 (`nft 1.0.6`, sem `destroy table`)** e **Debian 13 (`nft 1.1+`)**, o script sempre inicia com:

```nftables
table inet netmonitor_fw {}
flush table inet netmonitor_fw

table inet netmonitor_fw {
    # sets, subchains e base chains em uma única transação netlink
}
```

### 4.2 Detecção, requisito de namespace de rede e convivência com gerenciadores existentes

`FirewallCall::ProbeEnvironment` inspeciona o host sem alterar nada: versão do `nft`, `CAP_NET_ADMIN` (via `/proc/self/status` `CapEff`), se o agente roda em container com **namespace de rede isolado** (`in_container` sem `network_mode: host`), `ufw.service`/cadeias `ufw-*`, `firewalld.service`/`inet firewalld`, `iptables-nft` (`ip filter`/`ip nat`), `iptables-legacy` (`/proc/net/ip_tables_names`), Docker/Podman (`ip docker-bridges`, `DOCKER*`, bridges de `is_container_bridge_name`), Fail2ban (`f2b-*`) e WireGuard (`wg*`).

> **Importante — agente em container vs. host netns (`AGENTS.md §3` e `§7`):** no `docker-compose.yml` publicado, o `netmonitor-agent` local roda em bridge netns **sem** `network_mode: host` e **sem** `CAP_NET_ADMIN` (o compose padrão não é alterado). Gerenciar o firewall de um servidor Debian/Linux exige binário nativo instalado via `systemd` com `AmbientCapabilities=CAP_NET_ADMIN` (caminho recomendado) ou container opt-in explícito com `network_mode: host` + `CAP_NET_ADMIN`. Quando `ProbeEnvironment` detecta container em netns isolado ou falta da capability, retorna `Capability { available: false }` e bloqueia qualquer `apply` com **`agent_isolated_netns`** ou **`agent_missing_cap_net_admin`**, garantindo que o agente nunca altere o netns do próprio container.

| `CoexistenceMode` | Quando usar | Comportamento | Persistência em disco |
| :--- | :--- | :--- | :--- |
| **`ObserveOnly`** (padrão se `ufw`/`firewalld` ativo) | Servidor recém-descoberto com outro firewall gerenciando o host. | Somente `inspect` + telemetria + importação. `apply` retorna `Blocker` (`coexistence_manager_active`) até escolha do operador. | Nenhuma. |
| **`CoexistIsolatedTable`** (padrão em servidor limpo ou só com Docker/WG/Fail2ban) | Servidor Debian limpo ou com Docker/WireGuard/Fail2ban. | Opera só em `table inet netmonitor_fw`. Preserva `ip nat`, `ip filter`, `ip docker-bridges` e `wg*`. Com `ufw`/`firewalld` exige aceite explícito de sobreposição de filtro (`Warning` contínuo). | Grava `/etc/nftables.d/netmonitor.nft` (`0640`) e inclui via `include "/etc/nftables.d/*.nft"` em `/etc/nftables.conf` (backup único `.netmonitor.bak`, sem `flush ruleset`). |
| **`TakeoverAfterImport`** | Migração guiada a partir de `ufw`, `firewalld` ou `iptables-nft`. | 1) `import_ruleset` gera `CanonicalRuleset` + `ImportReport`; 2) `dry_run`; 3) `apply` com `commit-confirm`; 4) só após `confirm`, orienta/executa desativação do gerenciador anterior preservando Docker. | `/etc/nftables.d/netmonitor.nft` + `nftables.service` habilitado. |

**Coexistência com Docker (`FORWARD`):** no Netfilter, todos os hooks `forward` precisam aceitar o pacote. Quando Docker é detectado, `chain forward` de `inet netmonitor_fw` usa **`priority filter - 5` (`-5`)**:
1. Aplica primeiro eventuais regras explícitas da zona `role: container` (permitindo restringir portas publicadas por `-p`, fechando o famoso bypass do Docker);
2. Para o tráfego restante de bridges de container (`docker0`, `br-*`), aceita em `netmonitor_fw` para delegar o isolamento entre redes ao próprio Docker (`priority 0`).

### 4.3 Protocolo fechado `Command::Firewall` (`PROTOCOL_VERSION` 15) e guardas no agente

No `backend/crates/agent-protocol/`:
- **`Permission::FirewallRead` (`"firewall_read"`)** — fora do padrão: `ProbeEnvironment`, `Inspect`, `DryRun`, `ReadCounters`, `Command::SetFirewallLive { intervalMs }`, e eventos `AgentEvent::FirewallTrafficLive` (`Body::Event`) / `FirewallTrafficRollup` (`Body::Delivery`).
- **`Permission::Firewall` (`"firewall"`)** — fora do padrão (implica `FirewallRead`): `Apply`, `Confirm`, `Rollback`, `QuickBlock { family: IpFamily, direction: QuickBlockDirection, element: String, timeout_secs: Option<u64>, action: QuickBlockAction }`.
  - **`QuickBlock` estritamente fechado (sem `set_name: String` vindo da central):** o agente mapeia `(family, direction)` exclusivamente aos 4 sets fixos da tabela `inet netmonitor_fw`: `nm_quick_block_in_v4`, `nm_quick_block_in_v6`, `nm_quick_block_out_v4` e `nm_quick_block_out_v6`, e valida `element` como `IpNet` estrito antes de chamar `Command::new("nft")`.

**Guardas locais no `netmonitor-agent` (`crates/firewall/src/agent/`):**
1. **Zero shell:** invoca `Command::new("nft")` diretamente passando script por `stdin` ou argumentos estruturados fixos.
2. **Validador estrutural de escopo (`validate_nft_script_scope`):** faz varredura léxica por nível de chaves (`depth`) — não apenas substring:
   - Teto de tamanho: `2 MiB`; chaves obrigatoriamente balanceadas;
   - No nível raiz (`depth == 0`), aceita **exclusivamente** comentários `#...`, linhas em branco, `table inet netmonitor_fw {}`, `flush table inet netmonitor_fw` e uma única abertura `table inet netmonitor_fw { ... }`;
   - Recusa qualquer `include`, `define`, `redefine`, `undefine`, `flush ruleset`, `delete`/`destroy`/`flush` ou definição de `table` fora desse bloco;
   - Dentro de `table inet netmonitor_fw { ... }`, confirma a presença de `chain management_guard_in` e `chain management_guard_out` quando `managementGuard` estiver ativo.
3. **Privilégio mínimo:** requer apenas `AmbientCapabilities=CAP_NET_ADMIN` no unit systemd (sem exigir root pleno quando sem Docker) e recusa execução em netns isolado de container (`agent_isolated_netns`).
4. **Persistência segura:** `/etc/nftables.d/netmonitor.nft` só é escrito **após `Confirm`**; durante o `commit-confirm`, o backup e o marcador `pending.json` ficam em `<state_dir>/firewall/`.

### 4.4 Exemplo de ruleset gerado (Debian `nftables`)

```nftables
# Gerado pelo NetMonitor FirewallDriver (DebianNftables)
# Schema: 1 | Coexistência: coexist_isolated_table
table inet netmonitor_fw {}
flush table inet netmonitor_fw

table inet netmonitor_fw {
    # Sets dinâmicos de resposta rápida (ingress e egress, O(1), TTL nativo no kernel)
    set nm_quick_block_in_v4 {
        type ipv4_addr
        flags interval, timeout
    }
    set nm_quick_block_in_v6 {
        type ipv6_addr
        flags interval, timeout
    }
    set nm_quick_block_out_v4 {
        type ipv4_addr
        flags interval, timeout
    }
    set nm_quick_block_out_v6 {
        type ipv6_addr
        flags interval, timeout
    }
    set nm_grp_escritorio_v4 {
        type ipv4_addr
        flags interval
        auto-merge
        elements = { 10.20.0.0/24, 198.51.100.10 }
    }
    set nm_svc_web_tcp {
        type inet_service
        flags interval
        elements = { 80, 443 }
    }

    # Anti-lockout obrigatório (priority = -1000) — avaliado antes de quick_block (in/out) e drops
    chain management_guard_in {
        iifname "lo" accept comment "nm:guard:loopback"
        ct state established,related accept comment "nm:guard:established"
        iifname "wg0" accept comment "nm:guard:vpn_iface"
        ip saddr { 10.8.0.0/24, 192.168.1.0/24 } tcp dport 22 counter accept comment "nm:guard:ssh"
    }

    chain management_guard_out {
        oifname "lo" accept comment "nm:guard:loopback_out"
        ct state established,related accept comment "nm:guard:established_out"
        ip daddr 10.8.0.1 tcp dport 3333 accept comment "nm:guard:agent_egress"
    }

    # Subchain auxiliar: garante que limit rate no log NUNCA anule o veredito drop!
    chain log_drop_a1b2c3d4 {
        limit rate 30/minute burst 10 packets log prefix "NM_FW:a1b2c3d4:drop "
        counter drop comment "nm:a1b2c3d4-0000-4000-8000-000000000001"
    }

    chain zone_wan_in {
        tcp dport @nm_svc_web_tcp counter accept comment "nm:11111111-0000-4000-8000-000000000001"
        ip saddr @nm_grp_escritorio_v4 tcp dport 5432 counter accept comment "nm:22222222-0000-4000-8000-000000000002"
        tcp dport 23 jump log_drop_a1b2c3d4
        counter drop comment "nm:zone:wan:input_policy"
    }

    chain input {
        type filter hook input priority filter; policy drop;
        jump management_guard_in
        ip saddr @nm_quick_block_in_v4 limit rate 30/minute burst 10 packets log prefix "NM_FW:qblock00:drop "
        ip saddr @nm_quick_block_in_v4 counter drop comment "nm:quick_block:in_v4"
        ip6 saddr @nm_quick_block_in_v6 counter drop comment "nm:quick_block:in_v6"
        ct state invalid counter drop comment "nm:default:drop_invalid"
        tcp flags & (fin|syn|rst|ack) == syn limit rate over 25/second burst 50 packets counter drop comment "nm:default:syn_flood"
        iifname { "eth0" } jump zone_wan_in
        counter drop comment "nm:default:input_policy"
    }

    chain forward {
        type filter hook forward priority filter - 5; policy drop;
        ct state established,related accept comment "nm:default:fwd_established"
        ip saddr @nm_quick_block_in_v4 counter drop comment "nm:quick_block:fwd_in_v4"
        ip6 saddr @nm_quick_block_in_v6 counter drop comment "nm:quick_block:fwd_in_v6"
        ip daddr @nm_quick_block_out_v4 limit rate 30/minute burst 10 packets log prefix "NM_FW:qblock00:drop "
        ip daddr @nm_quick_block_out_v4 counter drop comment "nm:quick_block:fwd_out_v4"
        ip6 daddr @nm_quick_block_out_v6 counter drop comment "nm:quick_block:fwd_out_v6"
        iifname { "docker0", "br-*" } accept comment "nm:coexist:docker_in"
        oifname { "docker0", "br-*" } accept comment "nm:coexist:docker_out"
        counter drop comment "nm:default:forward_policy"
    }

    chain output {
        type filter hook output priority filter; policy accept;
        jump management_guard_out
        ip daddr @nm_quick_block_out_v4 limit rate 30/minute burst 10 packets log prefix "NM_FW:qblock00:drop "
        ip daddr @nm_quick_block_out_v4 counter drop comment "nm:quick_block:out_v4"
        ip6 daddr @nm_quick_block_out_v6 counter drop comment "nm:quick_block:out_v6"
    }

    chain prerouting {
        type nat hook prerouting priority dstnat; policy accept;
        iifname { "eth0" } tcp dport 8443 dnat ip to 10.20.0.50:443 comment "nm:nat:33333333-0000-4000-8000-000000000003"
    }

    chain postrouting {
        type nat hook postrouting priority srcnat; policy accept;
        oifname { "eth0" } masquerade comment "nm:zone:wan:masquerade"
    }
}
```

---

## 5. Driver OpenWrt (`OpenwrtFw4Driver`)

Módulo: `backend/crates/firewall/src/drivers/openwrt_fw4/` (`mod.rs`, `compiler.rs`, `parser.rs`, `import.rs`, `rollback.rs`, `snapshots/`).

### 5.1 Requisitos de plataforma e coleta única delimitada

Exige OpenWrt ≥ 22.03 com **`fw4`**. A inspeção executa uma única chamada `DeviceAccess::exec_ssh` somente-leitura (padrão de `openwrt_adapter.rs`):

```sh
printf '===RELEASE===\n'; cat /etc/openwrt_release 2>/dev/null
printf '===FW4===\n'; command -v fw4 2>/dev/null; command -v nft 2>/dev/null; command -v ubus 2>/dev/null
printf '===UCI_CHANGES===\n'; uci changes firewall 2>/dev/null
printf '===UCI_FIREWALL===\n'; uci -X show firewall 2>/dev/null
printf '===UCI_NETWORK===\n'; uci -X show network 2>/dev/null
printf '===NET_DUMP===\n'; ubus call network.interface dump 2>/dev/null
printf '===NFT_FW4===\n'; nft -j list table inet fw4 2>/dev/null
printf '===PENDING_TX===\n'; cat /tmp/nm-fw-tx/pending.json 2>/dev/null
```

- Sem `fw4` (OpenWrt ≤ 21.02 com `fw3`): emite **`Blocker` (`openwrt_legacy_fw3`)** — libera apenas leitura/exportação.
- `uci changes firewall` não vazio: emite **`Blocker` (`openwrt_uncommitted_uci_changes`)** para jamais sobrescrever ou descartar edições pendentes do LuCI/operador.

### 5.2 Seções nomeadas (`nm_*`) e convivência com UCI existente

Seguindo o padrão idempotente de `backend/crates/vpn/src/profiles/openwrt.rs`, toda seção gerenciada usa nome determinístico com prefixo `nm_` (`nm_z_<slug>`, `nm_f_<hash8>`, `nm_g_<chave>`, `nm_r_<rule8>`, `nm_d_<rule8>`, `nm_n_<rule8>`, `nm_s_<slug>_v4|_v6`, `nm_qb_{in,out}_{v4,v6}`). Seções sem `nm_` (ex.: `vpn_netmonitor` da área VPN, `miniupnpd`, `banip`, `config include`) **nunca são apagadas** salvo adoção explícita (`externalRef`).

### 5.3 Validação (`fw4 check`) sem tocar na flash nem no kernel

O `fw4` (`/usr/share/ucode/fw4.uc`) lê `/etc/config/firewall` mesclado com o delta em RAM (`/tmp/.uci/firewall`). O `dry_run` roda:

```sh
set -e
[ -z "$(uci changes firewall)" ] || { echo "NM_ERR:uncommitted_uci_changes" >&2; exit 2; }
trap 'uci revert firewall >/dev/null 2>&1 || true' EXIT
uci batch <<'__NM_UCI_EOF__'
...comandos gerados...
__NM_UCI_EOF__
fw4 check
fw4 print
```

O `trap ... EXIT` garante `uci revert firewall` tanto no sucesso quanto na falha (não grava na flash e não chama `fw4 reload`). A saída de `fw4 print` volta como `RenderedArtifact { format: "nftables_compiled" }` para a aba avançada!

### 5.4 Aplicação atômica, rollback (`ubus` + fallback POSIX) e quick-block O(1)

1. **Caminho primário (`rpcd` / `ubus` nativo do OpenWrt):**
   - Cria sessão local `ubus` (socket Unix, sem senha), grava alterações na sessão e executa `ubus call uci apply '{"ubus_rpc_session":"<sid>","rollback":true,"timeout":60}'`.
   - O `rpcd` aplica, dispara `/etc/init.d/firewall reload` e reverte automaticamente se `ubus call uci confirm` não chegar antes do timeout.
2. **Caminho fallback (OpenWrt headless sem `rpcd`):**
   - Copia `/etc/config/firewall` para `/tmp/nm-fw-tx/<tx_id>/firewall.bak`, aplica `uci batch` + `uci commit firewall` + `fw4 check` (se falhar, restaura `.bak` imediatamente) + `fw4 reload`, e dispara watchdog POSIX desacoplado de SIGHUP:
     `( sleep <timeout>; if [ -f /tmp/nm-fw-tx/<tx_id>/pending ]; then cp /tmp/nm-fw-tx/<tx_id>/firewall.bak /etc/config/firewall && rm -rf /tmp/nm-fw-tx/<tx_id> /tmp/nm-fw-tx/pending.json && fw4 reload; fi ) </dev/null >/dev/null 2>&1 &`.
3. **Quick-block O(1) ingress e egress sem `fw4 reload`:**
   - **Ingress:** `nft add/delete element inet fw4 nm_qb_in_v4 { <cidr> [timeout <ttl>s] }` (e `_v6`; persistência em `/etc/netmonitor/fw-qb-in-v4.txt` para TTL ≥ 24 h / permanente);
   - **Egress:** `nft add/delete element inet fw4 nm_qb_out_v4 { <cidr> [timeout <ttl>s] }` (e `_v6`; `match='dest_ip'`, regra `nm_r_qblock_out_v4` com `src='*'`, `dest='wan'` avaliada **após** `nm_g_*`; persistência em `/etc/netmonitor/fw-qb-out-v4.txt`), evitando desgaste de flash e picos de CPU.

### 5.5 Exemplo de script `uci batch` gerado (OpenWrt `fw4`)

```uci
# Gerado pelo NetMonitor FirewallDriver (OpenwrtFw4)
delete firewall.nm_r_deadbeef

# IPSets de resposta rápida (ingress e egress)
set firewall.nm_qb_in_v4=ipset
set firewall.nm_qb_in_v4.name='nm_qb_in_v4'
set firewall.nm_qb_in_v4.family='ipv4'
set firewall.nm_qb_in_v4.loadfile='/etc/netmonitor/fw-qb-in-v4.txt'
delete firewall.nm_qb_in_v4.match
add_list firewall.nm_qb_in_v4.match='src_ip'

set firewall.nm_qb_out_v4=ipset
set firewall.nm_qb_out_v4.name='nm_qb_out_v4'
set firewall.nm_qb_out_v4.family='ipv4'
set firewall.nm_qb_out_v4.loadfile='/etc/netmonitor/fw-qb-out-v4.txt'
delete firewall.nm_qb_out_v4.match
add_list firewall.nm_qb_out_v4.match='dest_ip'

set firewall.nm_s_escritorio_v4=ipset
set firewall.nm_s_escritorio_v4.name='nm_s_escritorio_v4'
set firewall.nm_s_escritorio_v4.family='ipv4'
delete firewall.nm_s_escritorio_v4.match
add_list firewall.nm_s_escritorio_v4.match='net'
delete firewall.nm_s_escritorio_v4.entry
add_list firewall.nm_s_escritorio_v4.entry='10.20.0.0/24'
add_list firewall.nm_s_escritorio_v4.entry='198.51.100.10'

set firewall.nm_g_ssh=rule
set firewall.nm_g_ssh.name='nm:guard:ssh Acesso gerencia SSH'
set firewall.nm_g_ssh.enabled='1'
set firewall.nm_g_ssh.src='*'
set firewall.nm_g_ssh.proto='tcp'
set firewall.nm_g_ssh.dest_port='22'
delete firewall.nm_g_ssh.src_ip
add_list firewall.nm_g_ssh.src_ip='10.8.0.0/24'
add_list firewall.nm_g_ssh.src_ip='192.168.1.0/24'
set firewall.nm_g_ssh.target='ACCEPT'

set firewall.nm_r_qblock_in_v4=rule
set firewall.nm_r_qblock_in_v4.name='nm:qblock00 Bloqueio rapido entrada IPv4'
set firewall.nm_r_qblock_in_v4.enabled='1'
set firewall.nm_r_qblock_in_v4.family='ipv4'
set firewall.nm_r_qblock_in_v4.src='wan'
set firewall.nm_r_qblock_in_v4.ipset='nm_qb_in_v4 src'
set firewall.nm_r_qblock_in_v4.log='1'
set firewall.nm_r_qblock_in_v4.log_prefix='NM_FW:qblock00:drop '
set firewall.nm_r_qblock_in_v4.log_limit='30/minute'
set firewall.nm_r_qblock_in_v4.target='DROP'

set firewall.nm_r_qblock_out_v4=rule
set firewall.nm_r_qblock_out_v4.name='nm:qblock00 Bloqueio rapido saida IPv4'
set firewall.nm_r_qblock_out_v4.enabled='1'
set firewall.nm_r_qblock_out_v4.family='ipv4'
set firewall.nm_r_qblock_out_v4.src='*'
set firewall.nm_r_qblock_out_v4.dest='wan'
set firewall.nm_r_qblock_out_v4.ipset='nm_qb_out_v4 dest'
set firewall.nm_r_qblock_out_v4.log='1'
set firewall.nm_r_qblock_out_v4.log_prefix='NM_FW:qblock00:drop '
set firewall.nm_r_qblock_out_v4.log_limit='30/minute'
set firewall.nm_r_qblock_out_v4.target='DROP'

set firewall.nm_r_a1b2c3d4=rule
set firewall.nm_r_a1b2c3d4.name='nm:a1b2c3d4 Bloquear Telnet WAN'
set firewall.nm_r_a1b2c3d4.enabled='1'
set firewall.nm_r_a1b2c3d4.family='any'
set firewall.nm_r_a1b2c3d4.src='wan'
set firewall.nm_r_a1b2c3d4.proto='tcp'
set firewall.nm_r_a1b2c3d4.dest_port='23'
set firewall.nm_r_a1b2c3d4.log='1'
set firewall.nm_r_a1b2c3d4.log_prefix='NM_FW:a1b2c3d4:drop '
set firewall.nm_r_a1b2c3d4.log_limit='30/minute'
set firewall.nm_r_a1b2c3d4.target='DROP'

set firewall.nm_d_33333333=redirect
set firewall.nm_d_33333333.name='nm:33333333 HTTPS interno'
set firewall.nm_d_33333333.enabled='1'
set firewall.nm_d_33333333.target='DNAT'
set firewall.nm_d_33333333.src='wan'
set firewall.nm_d_33333333.dest='lan'
set firewall.nm_d_33333333.proto='tcp'
set firewall.nm_d_33333333.src_dport='8443'
set firewall.nm_d_33333333.dest_ip='10.20.0.50'
set firewall.nm_d_33333333.dest_port='443'
set firewall.nm_d_33333333.reflection='1'
```

---

## 6. Driver MikroTik RouterOS (`MikrotikRouterOsDriver`)

Módulo: `backend/crates/firewall/src/drivers/mikrotik_routeros/` (`mod.rs`, `compiler.rs`, `parser.rs`, `import.rs`, `rollback.rs`, `snapshots/`).

### 6.1 Transporte, credencial e requisitos de versão (`ADR 016` e `AGENTS.md §7`)

- **Transporte escolhido:** `DeviceAccess::exec_ssh` sobre `DeviceTransport` (`LocalTransport` ou `AgentTransport` via `Command::DeviceIo`), reutilizando **100%** da chave SSH `ed25519` dedicada + `PinnedHostKey` (TOFU) provisionada por `backend/crates/network/src/plugins/dedicated_access/mikrotik.rs`.
- **Zero aumento de privilégio:** o usuário `netmonitor` já criado pelo ADR 016 tem `policy="ssh,read,write,test,policy,sensitive"`, que **já cobre** `/ip/firewall/*`, `/ipv6/firewall/*`, `/interface/list/*`, `/ip/traffic-flow`, `/system/script` e `/system/scheduler` — mantendo fora `winbox`, `web`, `api`, `rest-api`, `ftp`, `telnet` e `reboot`.
- **Versões suportadas:**
  - **RouterOS ≥ 7.12 (alvo principal):** suporta chave `ed25519` dedicada (rotinas 24/7 de drift, expiração e bloqueio rápido), `/ipv6/firewall/nat` e sintaxe moderna `/ip/firewall/...`.
  - **RouterOS 6.43 – 7.11:** suportado sob demanda com credencial de sessão `ask` (sem chave `ed25519`), emitindo `Warning` (`routeros_legacy_v6_limited`); `/ipv6/firewall/nat` indisponível no v6 (`Blocker` se o ruleset contiver NAT IPv6).
- **Tratamento obrigatório de erros do RouterOS:** como documentado em `dedicated_access/mikrotik.rs`, o RouterOS frequentemente retorna `exit_code = 0` mesmo em erro. Toda execução verifica a saída contra os marcadores textuais (`failure:`, `syntax error`, `expected `, `bad command name`, `no such item`, `input does not match`, `not enough permissions`, `ambiguous value`) além do `exit_code`.

### 6.2 Coleta única delimitada (`inspect`)

Numa única chamada `DeviceAccess::exec_ssh` somente-leitura (compatível com v6 e v7), o driver lê versão, interfaces, listas de interfaces, estado IPv6, todas as tabelas de firewall com contadores (`print terse without-paging`) e eventual watchdog pendente:

```rsc
:put "===VERSION==="; :put [/system resource get version]
:put "===IPV6_SETTINGS==="; :do { /ipv6 settings print without-paging } on-error={ :put "disabled" }
:put "===IFACES==="; /interface print terse without-paging
:put "===IFACE_LISTS==="; /interface list print terse without-paging
:put "===IFACE_MEMBERS==="; /interface list member print terse without-paging
:put "===IP_FILTER==="; /ip firewall filter print terse without-paging
:put "===IP_NAT==="; /ip firewall nat print terse without-paging
:put "===IP_RAW==="; /ip firewall raw print terse without-paging
:put "===IP_MANGLE==="; /ip firewall mangle print terse without-paging
:put "===IP_ADDRLIST==="; /ip firewall address-list print terse without-paging
:put "===IPV6_FILTER==="; :do { /ipv6 firewall filter print terse without-paging } on-error={}
:put "===IPV6_NAT==="; :do { /ipv6 firewall nat print terse without-paging } on-error={}
:put "===IPV6_RAW==="; :do { /ipv6 firewall raw print terse without-paging } on-error={}
:put "===IPV6_MANGLE==="; :do { /ipv6 firewall mangle print terse without-paging } on-error={}
:put "===IPV6_ADDRLIST==="; :do { /ipv6 firewall address-list print terse without-paging } on-error={}
:put "===SCHEDULERS==="; /system scheduler print terse without-paging where name~"^nm-fw-wd-"
```

### 6.3 Escopo parcial (`comment="nm:..."`), ordem segura (`place-before`) e FastTrack

1. **Ownership cirúrgico por comentário `nm:`:**
   - Toda regra, NAT, raw, mangle, address-list e interface-list gerenciada pelo NetMonitor leva `comment="nm:<identificador>"` (evoluindo a convenção `TAG = "NetMonitor"` de `backend/crates/vpn/src/profiles/mikrotik.rs`).
   - Regras manuais do Winbox ou de outros sistemas **nunca são apagadas**. Se houver regras não gerenciadas em `/ip/firewall/filter` ou `nat`, o driver sinaliza `mikrotik_unmanaged_rules_present` (`Info`/`Warning`) e **não** insere regra terminal `nm:default:drop` acima de regras manuais não adotadas (para não quebrar tráfego existente silenciosamente).
2. **Troca ordenada sem janela desprotegida (âncora por ID interno / `move ... destination=0`):**
   - Como o RouterOS aplica linha a linha (`supportsAtomicCommit = false`, aviso `routeros_non_atomic_apply`), remover regras antigas antes de adicionar as novas criaria janela sem proteção ou lockout. Além disso, **em `SshExec` não-interativo no RouterOS, `place-before=0/1/2` numérico falha sem `print` prévio ou em chain vazia** (razão pela qual `backend/crates/vpn/src/profiles/mikrotik.rs` usa `move [find ...] destination=0`).
   - O driver resolve os dois problemas em **3 fases dentro de um único bloco `:do { ... } on-error={ ... }`**:
     1. **Inserção transitória (`nm-next:<tx8>:*`) com âncora por ID interno**: em cada tabela (`raw`, `filter`, `nat`, `mangle`), captura o primeiro ID interno existente (`:local anchor ([/ip/firewall/filter/find]->0);`). Se `[:len $anchor] > 0`, cada regra `nm-next` é adicionada em sequência com `place-before=$anchor` (que aceita ID interno `*N` sem `print` prévio e preserva a ordem exata `(priority ASC, id ASC)` **acima** de eventuais regras manuais!); se a chain estiver vazia, adiciona normalmente na ordem exata. Como garantia extra, regras `nm-next:<tx8>:guard:*` podem ser movidas para o topo absoluto via `move [find comment="..."] destination=0` (em ordem inversa). As regras `nm:*` antigas permanecem ativas durante toda a inserção!
     2. **Remoção das antigas**: `/ip/firewall/filter/remove [find comment~"^nm:"]` (apaga apenas as antigas, preservando `nm-next:<tx8>:*` e regras manuais);
     3. **Promoção de tag**: renomeia `comment` de `nm-next:<tx8>:<resto>` → `nm:<resto>` (mantendo estabilidade de `stateHash` e `comment="nm:<uuid>"`).
3. **Detecção de FastTrack (`routeros_fasttrack_detected`):**
   - O parser detecta qualquer regra ativa com `action=fasttrack-connection` em `/ip/firewall/filter` e emite **`Warning` (`routeros_fasttrack_detected`)**, alertando a UI que fluxos FastTrack pulam contadores de regras subsequentes e regras `mangle`/queues (explicando eventual divergência nos gráficos de tráfego e permitindo ao operador manter ou desativar FastTrack conscientemente).
4. **Quick-block O(1) ingress e egress em `/ip/firewall/raw` + `address-list`:**
   - O bloqueio de 1 clique escolhe a lista fixa pela direção (`Ingress` → `nm-quick-block`; `Egress` → `nm-quick-block-egress`) e executa **um único comando O(1)** sem tocar nas regras de filtro:
     ```rsc
     :if ([:len [/ip/firewall/address-list/find list="nm-quick-block" address="203.0.113.50"]] = 0) do={
       /ip/firewall/address-list/add list="nm-quick-block" address="203.0.113.50" timeout=1h comment="nm:qb:<block_id>"
     } else={
       /ip/firewall/address-list/set [find list="nm-quick-block" address="203.0.113.50"] timeout=1h
     }
     ```
   - Em `/ip/firewall/raw` (`chain=prerouting`), regras fixas no topo garantem performance máxima (descarta ataques antes do `conntrack`) **com trava anti-lockout completa (ingress, egress e VPN)**:
     1. `in-interface="wg-netmonitor" action=accept comment="nm:guard:raw_vpn"` (nunca derruba o túnel VPN!)
     2. `src-address-list="nm-mgmt-guard" action=accept comment="nm:guard:raw_mgmt_in"`
     3. `dst-address-list="nm-mgmt-guard" action=accept comment="nm:guard:raw_mgmt_out"` (contém central, CIDR da VPN e gerência — impede que um bloqueio `egress` corte a gerência!)
     4. `src-address-list="nm-quick-block"` → par `action=log limit=30/1m,10:packet log-prefix="NM_FW:qblock00:drop "` + `action=drop`
     5. `dst-address-list="nm-quick-block-egress"` → par `action=log limit=30/1m,10:packet log-prefix="NM_FW:qblock00:drop "` + `action=drop`
   - Para IPv6, o par equivalente opera em `/ipv6/firewall/address-list` e `/ipv6/firewall/raw`.
   - `quick_unblock` executa `/ip/firewall/address-list/remove [find list="<nm-quick-block|egress>" address="..."]`.

### 6.4 Dry-run, Safe Mode vs. Watchdog local no `/system/scheduler` (`commit-confirm`)

- **Dry-run (`supportsDryRunNative = false`):** o RouterOS não possui equivalente a `nft -c -f` nem `fw4 check`. O `dry_run` executa: (1) validação estática rigorosa do script gerado + escape `escape_routeros` na central; (2) verificação remota somente-leitura de pré-requisitos (versão, IPv6 habilitado, existência das interfaces citadas em `FirewallZone.interfaces`, ausência de `nm-fw-wd-*` pendente e `baseStateHash` intacto); (3) retorna `Info` (`routeros_dry_run_static_only`) deixando explícito na UI que a sintaxe foi validada estaticamente.
- **Por que `commit-confirm` usa `/system/scheduler` em vez de depender só do Safe Mode (`Ctrl+X`)?**
  - O **Safe Mode** do RouterOS exige manter um PTY SSH interativo aberto durante toda a contagem regressiva de 60 s, incompatível com `DeviceIoCall::SshExec` (operações unitárias autocontidas, [ADR 012](../adr/012-plugins-de-dispositivo.md)) e vulnerável a quedas transitórias da central/navegador.
  - Em contrapartida, **o watchdog em `/system/scheduler` roda localmente no RouterOS** e sobrevive à queda da sessão SSH, sem precisar de `reboot` (evitando `/system/backup load`, que reiniciaria o roteador e exigiria permissão `reboot` fora do grupo `netmonitor` do ADR 016!).
- **Mecanismo de watchdog imune à virada de meia-noite e ao limite de tamanho de `/system/script`:**
  1. Antes de alterar qualquer regra, o driver grava o script de reversão cirúrgica exata (remove `nm-next:*`/`nm:*` aplicados e restaura o snapshot das regras `nm:*` anteriores):
     - **Padrão (script ≤ 3 500 bytes):** grava em `/system/script` (`name="nm-fw-rb-<tx8>"`, `policy="read,write,policy,test"`).
     - **Fallback para rulesets grandes (> 3 500 bytes, evitando o limite de tamanho de `/system/script` em RouterOS antigos/médios):** grava o script de rollback em arquivo no roteador (`/file/add name="nm-fw-rb-<tx8>.rsc" contents="..."` em blocos seguros) e o scheduler invoca `/import file-name="nm-fw-rb-<tx8>.rsc"` (removendo o arquivo após reversão ou confirmação).
  2. Cria o scheduler de 2 pulsos exigindo **`start-time=now`** (obrigatório no RouterOS v7 — omitir `start-time` cai em `startup` e não dispararia antes de um reboot!) com `interval=<timeout>s`:
     ```rsc
     /system/scheduler/add name="nm-fw-wd-<tx8>" start-time=now interval=60s \
         comment="nm:watchdog:<tx_id>:init" \
         on-event=":if ([:len [/system/scheduler/find name=\"nm-fw-wd-<tx8>\" comment~\":armed\"]] > 0) do={ /system/script/run nm-fw-rb-<tx8>; /system/scheduler/remove [find name=\"nm-fw-wd-<tx8>\"]; /system/script/remove [find name=\"nm-fw-rb-<tx8>\"]; } else={ /system/scheduler/set [find name=\"nm-fw-wd-<tx8>\"] comment=\"nm:watchdog:<tx_id>:armed\"; }"
     ```
     - Pulso `t = 0` (`start-time=now`): muda o comentário de `:init` para `:armed`.
     - Pulso `t = <timeout>s`: encontrando `:armed`, dispara o rollback e limpa o scheduler e o script/arquivo!
     - **Vantagens:** imune à virada `23:59:30 → 00:00:30`, cancelável instantaneamente em `confirm(tx_id)` sem `:delay` travado, sem `reboot`.
  3. O bloco de aplicação roda dentro de `:do { ... } on-error={ /system/script/run nm-fw-rb-<tx8>; :error "nm_apply_failed" }`, revertendo na hora se qualquer comando falhar no meio do lote.
  4. `confirm(tx_id)` remove `/system/scheduler` `nm-fw-wd-<tx8>` e `/system/script` `nm-fw-rb-<tx8>` (ou `/file` `nm-fw-rb-<tx8>.rsc`). `rollback(tx_id)` dispara a reversão imediatamente e limpa os artefatos.

### 6.5 Exemplo de script RouterOS gerado (`.rsc`)

```rsc
# Gerado pelo NetMonitor FirewallDriver (MikrotikRouterOs)
# Schema: 1 | Escopo: gerenciado por tag comment="nm:*" (regras manuais preservadas)

# 1. Zonas via /interface/list
:if ([:len [/interface/list/find name="nm-z-wan"]] = 0) do={
    /interface/list/add name="nm-z-wan" comment="nm:zone:wan"
}
/interface/list/member/remove [find list="nm-z-wan" comment="nm:zone:wan"]
/interface/list/member/add list="nm-z-wan" interface="ether1" comment="nm:zone:wan"

# 2. Address lists (gerencia anti-lockout + grupos canonicos)
/ip/firewall/address-list/remove [find list="nm-mgmt-guard" comment~"^nm:"]
/ip/firewall/address-list/add list="nm-mgmt-guard" address="10.8.0.0/24" comment="nm:guard:cidr"
/ip/firewall/address-list/add list="nm-mgmt-guard" address="192.168.1.0/24" comment="nm:guard:cidr"

/ip/firewall/address-list/remove [find list="nm-grp-escritorio" comment~"^nm:"]
/ip/firewall/address-list/add list="nm-grp-escritorio" address="10.20.0.0/24" comment="nm:grp:escritorio"
/ip/firewall/address-list/add list="nm-grp-escritorio" address="198.51.100.10" comment="nm:grp:escritorio"

# 3. Protecao rapida em /ip/firewall/raw (antes do conntrack; ancora por ID interno — sem place-before=0 numerico!)
:local rawAnchor ([/ip/firewall/raw/find]->0);
:if ([:len $rawAnchor] > 0) do={
    /ip/firewall/raw/add chain=prerouting in-interface="wg-netmonitor" action=accept place-before=$rawAnchor comment="nm-next:7f3a12bc:guard:raw_vpn"
    /ip/firewall/raw/add chain=prerouting src-address-list="nm-mgmt-guard" action=accept place-before=$rawAnchor comment="nm-next:7f3a12bc:guard:raw_mgmt_in"
    /ip/firewall/raw/add chain=prerouting dst-address-list="nm-mgmt-guard" action=accept place-before=$rawAnchor comment="nm-next:7f3a12bc:guard:raw_mgmt_out"
    /ip/firewall/raw/add chain=prerouting src-address-list="nm-quick-block" limit=30/1m,10:packet action=log log-prefix="NM_FW:qblock00:drop " place-before=$rawAnchor comment="nm-next:7f3a12bc:quick_block:raw_in_log"
    /ip/firewall/raw/add chain=prerouting src-address-list="nm-quick-block" action=drop place-before=$rawAnchor comment="nm-next:7f3a12bc:quick_block:raw_in_v4"
    /ip/firewall/raw/add chain=prerouting dst-address-list="nm-quick-block-egress" limit=30/1m,10:packet action=log log-prefix="NM_FW:qblock00:drop " place-before=$rawAnchor comment="nm-next:7f3a12bc:quick_block:raw_out_log"
    /ip/firewall/raw/add chain=prerouting dst-address-list="nm-quick-block-egress" action=drop place-before=$rawAnchor comment="nm-next:7f3a12bc:quick_block:raw_out_v4"
} else={
    /ip/firewall/raw/add chain=prerouting in-interface="wg-netmonitor" action=accept comment="nm-next:7f3a12bc:guard:raw_vpn"
    /ip/firewall/raw/add chain=prerouting src-address-list="nm-mgmt-guard" action=accept comment="nm-next:7f3a12bc:guard:raw_mgmt_in"
    /ip/firewall/raw/add chain=prerouting dst-address-list="nm-mgmt-guard" action=accept comment="nm-next:7f3a12bc:guard:raw_mgmt_out"
    /ip/firewall/raw/add chain=prerouting src-address-list="nm-quick-block" limit=30/1m,10:packet action=log log-prefix="NM_FW:qblock00:drop " comment="nm-next:7f3a12bc:quick_block:raw_in_log"
    /ip/firewall/raw/add chain=prerouting src-address-list="nm-quick-block" action=drop comment="nm-next:7f3a12bc:quick_block:raw_in_v4"
    /ip/firewall/raw/add chain=prerouting dst-address-list="nm-quick-block-egress" limit=30/1m,10:packet action=log log-prefix="NM_FW:qblock00:drop " comment="nm-next:7f3a12bc:quick_block:raw_out_log"
    /ip/firewall/raw/add chain=prerouting dst-address-list="nm-quick-block-egress" action=drop comment="nm-next:7f3a12bc:quick_block:raw_out_v4"
}

# 4. Regras de filtro (/ip/firewall/filter) — inseridas em bloco ordenado acima da ancora (ID interno *N)
:local fltAnchor ([/ip/firewall/filter/find]->0);
:if ([:len $fltAnchor] > 0) do={
    /ip/firewall/filter/add chain=input connection-state=established,related,untracked action=accept place-before=$fltAnchor comment="nm-next:7f3a12bc:guard:established"
    /ip/firewall/filter/add chain=input src-address-list="nm-mgmt-guard" protocol=tcp dst-port=22 action=accept place-before=$fltAnchor comment="nm-next:7f3a12bc:guard:ssh"
    /ip/firewall/filter/add chain=input in-interface="wg-netmonitor" action=accept place-before=$fltAnchor comment="nm-next:7f3a12bc:guard:vpn"
    /ip/firewall/filter/add chain=input connection-state=invalid action=drop place-before=$fltAnchor comment="nm-next:7f3a12bc:default:drop_invalid"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" protocol=tcp dst-port="80,443" action=accept place-before=$fltAnchor comment="nm-next:7f3a12bc:11111111-0000-4000-8000-000000000001"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" protocol=tcp dst-port=23 limit=30/1m,10:packet action=log log-prefix="NM_FW:a1b2c3d4:drop " place-before=$fltAnchor comment="nm-next:7f3a12bc:log:a1b2c3d4-0000-4000-8000-000000000001"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" protocol=tcp dst-port=23 action=drop place-before=$fltAnchor comment="nm-next:7f3a12bc:a1b2c3d4-0000-4000-8000-000000000001"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" action=drop place-before=$fltAnchor comment="nm-next:7f3a12bc:zone:wan:input_policy"
} else={
    /ip/firewall/filter/add chain=input connection-state=established,related,untracked action=accept comment="nm-next:7f3a12bc:guard:established"
    /ip/firewall/filter/add chain=input src-address-list="nm-mgmt-guard" protocol=tcp dst-port=22 action=accept comment="nm-next:7f3a12bc:guard:ssh"
    /ip/firewall/filter/add chain=input in-interface="wg-netmonitor" action=accept comment="nm-next:7f3a12bc:guard:vpn"
    /ip/firewall/filter/add chain=input connection-state=invalid action=drop comment="nm-next:7f3a12bc:default:drop_invalid"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" protocol=tcp dst-port="80,443" action=accept comment="nm-next:7f3a12bc:11111111-0000-4000-8000-000000000001"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" protocol=tcp dst-port=23 limit=30/1m,10:packet action=log log-prefix="NM_FW:a1b2c3d4:drop " comment="nm-next:7f3a12bc:log:a1b2c3d4-0000-4000-8000-000000000001"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" protocol=tcp dst-port=23 action=drop comment="nm-next:7f3a12bc:a1b2c3d4-0000-4000-8000-000000000001"
    /ip/firewall/filter/add chain=input in-interface-list="nm-z-wan" action=drop comment="nm-next:7f3a12bc:zone:wan:input_policy"
}

# 5. NAT (Port Forward + Masquerade) e Mangle (MSS Clamping) — mesmo padrao de ancora por ID interno
/ip/firewall/nat/add chain=dstnat in-interface-list="nm-z-wan" protocol=tcp dst-port=8443 \
    action=dst-nat to-addresses=10.20.0.50 to-ports=443 \
    comment="nm-next:7f3a12bc:nat:33333333-0000-4000-8000-000000000003"
/ip/firewall/nat/add chain=srcnat out-interface-list="nm-z-wan" \
    action=masquerade comment="nm-next:7f3a12bc:zone:wan:masquerade"
/ip/firewall/mangle/add chain=forward out-interface-list="nm-z-wan" protocol=tcp tcp-flags=syn \
    tcp-mss=1453-65535 action=change-mss new-mss=clamp-to-pmtu passthrough=yes \
    comment="nm-next:7f3a12bc:zone:wan:mss"

# 6. Troca limpa: remove nm:* antigas e promove nm-next:7f3a12bc:* -> nm:*
/ip/firewall/raw/remove [find comment~"^nm:"]
/ip/firewall/filter/remove [find comment~"^nm:"]
/ip/firewall/nat/remove [find comment~"^nm:"]
/ip/firewall/mangle/remove [find comment~"^nm:"]
:foreach r in=[/ip/firewall/raw/find comment~"^nm-next:7f3a12bc:"] do={
    :local c [/ip/firewall/raw/get $r comment];
    /ip/firewall/raw/set $r comment=("nm:" . [:pick $c 17 [:len $c]]);
}
:foreach r in=[/ip/firewall/filter/find comment~"^nm-next:7f3a12bc:"] do={
    :local c [/ip/firewall/filter/get $r comment];
    /ip/firewall/filter/set $r comment=("nm:" . [:pick $c 17 [:len $c]]);
}
:foreach r in=[/ip/firewall/nat/find comment~"^nm-next:7f3a12bc:"] do={
    :local c [/ip/firewall/nat/get $r comment];
    /ip/firewall/nat/set $r comment=("nm:" . [:pick $c 17 [:len $c]]);
}
:foreach r in=[/ip/firewall/mangle/find comment~"^nm-next:7f3a12bc:"] do={
    :local c [/ip/firewall/mangle/get $r comment];
    /ip/firewall/mangle/set $r comment=("nm:" . [:pick $c 17 [:len $c]]);
}
```

---

## 7. Matriz de recursos não suportados / parciais e avisos na UI

Toda limitação é devolvida pelo compilador como `DriverDiagnostic { code: DriverDiagnosticCode, severity: Info | Warning | Blocker, itemId?: String, field?: String, message: String, fallbackBehavior?: String }` (`camelCase`, `ts-rs`). A UI (`docs/firewall/ux.md`) consome `DriverCapabilities` no editor e exibe `warnings`/`blockers` na prévia e no badge da regra.

| Recurso / Cenário | Debian (`nftables`) | OpenWrt (`fw4/uci`) | MikroTik (`RouterOS`) | `DriverDiagnosticCode` | Severidade | Aviso / ação na UI |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| OpenWrt ≤ 21.02 (`fw3`) | N/A | Não suportado | N/A | `openwrt_legacy_fw3` | `Blocker` | Banner explicando exigência de `fw4` (≥ 22.03); libera só leitura/exportação. |
| RouterOS 6.x (< 7.12) | N/A | N/A | Parcial (sem chave ed25519; sem NAT IPv6) | `routeros_legacy_v6_limited` | `Warning` (ou `Blocker` se NAT IPv6) | Avisa limitações do v6 e exige sessão `ask` para aplicar; sugere upgrade para v7.12+. |
| Dry-run nativo | `nft -c -f` | `fw4 check` | Validação estática apenas | `routeros_dry_run_static_only` | `Info` | Nota na prévia indicando validação estática + conferência de interfaces; reforça `commit-confirm`. |
| Aplicação atômica | Sim (transação netlink) | Sim (`fw4 reload` sobre nft) | Não (linha a linha com troca `nm-next`) | `routeros_non_atomic_apply` | `Info` | Explica aplicação ordenada + watchdog local no `/system/scheduler`. |
| FastTrack ativo no MikroTik | N/A | N/A | Pula contadores e `mangle` | `routeros_fasttrack_detected` | `Warning` | Badge no alvo avisando que tráfego FastTrack não soma em contadores de regras posteriores. |
| IPv6 desabilitado no RouterOS | N/A | `disable_ipv6` | `/ipv6/settings disable-ipv6=yes` | `routeros_ipv6_disabled` | `Warning` | Avisa que regras IPv6 foram omitidas enquanto o pacote/setting IPv6 estiver desligado. |
| Regras manuais pré-existentes no MikroTik | N/A | Preserva seções sem `nm_` | Preserva regras sem `nm:` | `mikrotik_unmanaged_rules_present` | `Info` / `Warning` | Mostra contagem de regras manuais do Winbox e alerta antes de ativar `default=drop` terminal. |
| `ufw` ou `firewalld` ativo no Debian | Bloqueia até escolha de modo | N/A | N/A | `coexistence_manager_active` | `Blocker` (`ObserveOnly`) / `Warning` | Diálogo de escolha: "Importar e migrar" ou "Conviver em tabela isolada". |
| Agente Debian em container com netns isolado | Bloqueia `apply` (evita mexer no netns do container) | N/A | N/A | `agent_isolated_netns` | `Blocker` | Banner orientando instalar `netmonitor-agent` nativo via `systemd` (ou container opt-in `network_mode: host`). |
| Agente Debian sem `CAP_NET_ADMIN` | Bloqueia `apply` / leitura netfilter | N/A | N/A | `agent_missing_cap_net_admin` | `Blocker` | Orienta adicionar `AmbientCapabilities=CAP_NET_ADMIN` no unit systemd do agente. |
| `iptables-legacy` com regras | Dois subsistemas paralelos | N/A | N/A | `coexistence_iptables_legacy_active` | `Warning` | Alerta que regras legadas continuam fora do `nftables`. |
| Docker detectado no Debian | Convivência automática | N/A | N/A | `coexistence_docker_detected` | `Info` | Chip explicando preservação de bridges e controle via zona `container`. |
| UCI não commitado no OpenWrt | N/A | Bloqueia `dry_run`/`apply` | N/A | `openwrt_uncommitted_uci_changes` | `Blocker` | Lista `uci changes firewall` e pede commit/revert no roteador antes. |
| Match por MAC em `output` | Não existe no kernel | Não suportado | Não suportado | `unsupported_mac_in_output` | `Blocker` | Destaca o campo `src.mac` e impede aplicar. |
| GeoIP sem base MMDB | Requer MMDB central | Requer MMDB + `loadfile` | Requer MMDB + limite de entradas | `unsupported_geoip_database` | `Blocker` | Link para ativar base MMDB em Configurações ou usar CIDRs manuais. |
| Lista enorme (GeoIP) em roteador | Suportado | Teto por alvo (`loadfile`) | Teto por alvo (`address-list`) | `ipset_entry_limit_exceeded` | `Warning` / `Blocker` | Protege RAM/CPU de roteadores modestos avisando quantidade de prefixos. |
| Grupo misto IPv4 + IPv6 | `_v4` + `_v6` | `_v4` + `_v6` | `/ip` + `/ipv6` `address-list` | `ipset_mixed_family_split` | `Info` | Nota discreta na prévia avançada. |
| `ServiceGroup` multi-protocolo | Set por protocolo | N seções `nm_r_<id>_<i>` | N regras `nm:<uuid>:<i>` | `service_group_expanded` | `Info` | Explica expansão determinística na aba avançada. |
| `allowEstablished`/`allowLoopback = false` | Suportado | Sempre ligado no `fw4` | Loopback implícito no RouterOS | `openwrt_established_always_on` / `openwrt_loopback_always_on` | `Warning` | Aviso inline na seção "Políticas padrão". |
| Fuso customizado em `schedule` | Local/UTC | Local/UTC | Local do roteador apenas (`utc` vira `Warning`) | `unsupported_schedule_timezone` | `Warning` | Restringe seletor de fuso conforme `capabilities`. |
| `PortForward` sem `destZone` | Inferido | Obrigatório no `redirect` | Obrigatório se `reflection=true` | `openwrt_redirect_missing_dest_zone` | `Blocker` | Destaca seletor de zona destino no formulário. |
| Interface de zona sem rede lógica UCI no OpenWrt | N/A | Cai para `list device` | N/A | `openwrt_zone_interface_unresolved` | `Info` | Informa que a interface foi vinculada diretamente como `device` no `fw4`. |
| NAT reflection (`hairpin`) | Emulado | Nativo (`reflection='1'`) | Emulado (`dst-address-type=local` + `srcnat masq`) | `nat_reflection_emulated` | `Info` | Nota na prévia mostrando regras extras geradas. |
| FQDN dinâmico / L7 | Resolução estática | Resolução estática | `address-list` aceita FQDN nativo no RouterOS! | `unsupported_fqdn_static_only` | `Warning` (Debian/OpenWrt) | No MikroTik, FQDN em `address-list` é resolvido nativamente pelo DNS do roteador; nos demais, avisa que é resolvido na compilação. |
| Regra com `expiresAt <= now` | Omitida | Omitida | Omitida | `rule_expired_omitted` | `Info` | Badge "Expirada" na tabela com ação renovar/remover. |
| Regra anti-lockout injetada | `management_guard_*` | `nm_g_*` | `nm:guard:*` + `nm-mgmt-guard` | `management_guard_injected` | `Info` | Resumo permanente na prévia ("Acesso de gerência preservado"). |
| Regra ou ação tenta violar/desabilitar `ManagementGuard` | Recusado | Recusado | Recusado | `management_guard_violation` | `Blocker` | Bloqueia aplicação (ou exige confirmação digitando o nome do alvo quando desabilitando explicitamente `ManagementGuard`). |
| Hash observado divergiu da revisão aplicada | `driftDiff` estruturado | `driftDiff` estruturado | `driftDiff` estruturado | `drift_detected` | `Warning` | Banner de drift com opções **Reconciliar** ou **Importar mudança manual**. |

---

## 8. Importação do estado existente (`parse_observed` e `import_ruleset`)

A importação é **100% pura** (sem rede) e devolve um `ImportReport` com fidelidade transparente: `Exact`, `Approximated { note }`, `UnsupportedRaw { raw_snippet, reason }` e `PreservedExternal { owner, table_or_section, rules_count }`. Nenhuma regra desconhecida é descartada silenciosamente.

### 8.1 Debian (`nft -j list ruleset`)

- Desserializa `libnftables-json` (`metainfo`, `table`, `chain`, `set`, `rule` com `expr[]`) em `drivers/nftables/parser.rs`.
- Classifica donos externos: `inet netmonitor_fw` (gerenciado), `ip docker-bridges` / `DOCKER*` (`PreservedExternal::Docker`; regras do admin em `DOCKER-USER` viram candidatas da zona `container`), `inet firewalld` (`PreservedExternal::Firewalld`, importável no modo `TakeoverAfterImport`), `ufw-user-*` (traduzido diretamente para `FirewallRule` com `origin: Imported`), `f2b-*` (`PreservedExternal::Fail2ban`).
- Expressões não modeláveis (`tproxy`, `queue`, `flow offload`, `meta mark` complexo) viram `UnsupportedRaw`.

### 8.2 OpenWrt (`uci -X show firewall` + `uci -X show network` + `ubus call network.interface dump`)

- Parser linha a linha em `drivers/openwrt_fw4/parser.rs` preserva ordem das seções e decodifica aspas/listas UCI.
- Correlaciona `list network` → `l3_device` via `network.interface dump` (alimentando `interfaces` + `logicalNetworks` e o mapa de `@trafego`).
- Mapeia `defaults`, `zone` (infere `role`, preservando `vpn_netmonitor` como `vpn`), `forwarding`, `ipset`, `rule`, `redirect`, `nat`; `config include` vira `PreservedExternal::OpenwrtInclude`.
- Cruza `nft -j list table inet fw4` para contadores (`!fw4: nm:<rule8>`) e quick-blocks ativos (`nm_qb_{in,out}_{v4,v6}`).

### 8.3 MikroTik (`print terse without-paging` / `/export`)

- Reaproveita o tokenizador `split_terse_tokens` (promovido de `backend/crates/network/src/topology/fdb/mikrotik_adapter.rs` para `core::shared`) em `drivers/mikrotik_routeros/parser.rs`.
- Lê na ordem exata de exibição (que é a ordem de avaliação no RouterOS!):
  1. `/interface/list` + `/interface/list/member` → `FirewallZone` (`WAN`→`wan`, `LAN`→`lan`, `nm-z-*`→gerenciada; interfaces soltas em regras sem lista geram zona inferida ou referência direta).
  2. `/ip/firewall/address-list` e `/ipv6/firewall/address-list` → `AddressGroup` (entradas `D` dinâmicas de `nm-quick-block`/`nm-quick-block-egress` vão para `activeQuickBlocks`; outras entradas `D` dinâmicas como listas de `add-src-to-address-list` viram `PreservedExternal::RouterosDynamic`).
  3. `/ip/firewall/{filter,nat,raw,mangle}` e `/ipv6/firewall/*`:
     - Regras com `comment~"^nm:"` são reconstruídas com fidelidade `Exact`.
     - Regras manuais (incluindo o defconf de fábrica do MikroTik e `"NetMonitor ICMP"`/`"NetMonitor SNMP"` de `profiles/mikrotik.rs`) são traduzidas para `FirewallRule` / `NatRule` (`origin: Imported`), preservando ordem relativa, `disabled`, `in-interface-list`, `src/dst-address(-list)`, `protocol`, `dst-port`, `action`, `log-prefix` e contadores (`bytes`/`packets`).
     - Ações exclusivas do RouterOS sem equivalente canônico (`fasttrack-connection`, `mark-routing`, `mark-packet`, `mark-connection`, `jump` para subchain customizada complexa, `add-src-to-address-list`, `layer7-protocol`, `tls-host`) geram **`UnsupportedRaw`** (com a linha RouterOS completa) ou **`PreservedExternal::RouterosNative`**, garantindo que o operador nunca perca QoS/Policy-Based Routing/FastTrack ao importar!

---

## 9. Aplicação atômica, anti-lockout e rollback (os 3 alvos)

Todos os alvos compartilham a mesma máquina de estados na central (`plan` → `dry_run` → `apply` com `baseStateHash` + `managementGuard` + watchdog local → `confirm` ou auto-rollback):

```mermaid
sequenceDiagram
    actor Admin as Operador (UI)
    participant API as Central (crates/firewall)
    participant Target as Alvo (Agente Debian / OpenWrt / MikroTik)

    Admin->>API: POST /plan (draft CanonicalRuleset)
    API->>API: compile(desired, ctx) [puro]
    API->>Target: dry_run (nft -c -f / fw4 check / checagem pré-req RouterOS)
    Target-->>API: DryRunResult
    API-->>Admin: ApplyPlan (diff, warnings, managementGuardSummary)

    Admin->>API: POST /apply (CommitConfirm, timeout=60s)
    API->>Target: apply(tx_id, baseStateHash, artifact, timeout=60s)
    Note over Target: 1) Confere baseStateHash<br/>2) Salva snapshot local<br/>3) Arma watchdog LOCAL (60s)<br/>4) Aplica (atômico nft/fw4; ordenado nm-next RouterOS)
    Target-->>API: ApplyReceipt (tx_id, confirmDeadline, remainingSecs, serverNow, autoRollbackArmed=true)
    API-->>Admin: SSE firewall:apply_progress (pending_confirm, countdown)

    alt Conectividade OK — Operador confirma
        Admin->>API: POST /confirm (tx_id)
        API->>Target: confirm(tx_id)
        Note over Target: Cancela watchdog local e consolida<br/>(grava /etc/nftables.d / ubus confirm / remove scheduler)
        Target-->>API: ConfirmReceipt
        API-->>Admin: SSE firewall:target_updated (status=synced)
    else Lockout ou timeout (60s)
        Note over Target: Watchdog LOCAL reverte sozinho:<br/>Debian: nft -f backup.nft<br/>OpenWrt: ubus rollback / fw4 reload<br/>MikroTik: /system/script/run nm-fw-rb-tx8
        API-->>Admin: SSE firewall:target_updated (status=synced, rolledBack=true)
    end
```

### Casos de borda por plataforma

| Caso de borda | Debian (`netmonitor-agent`) | OpenWrt (`fw4/uci`) | MikroTik (`RouterOS`) |
| :--- | :--- | :--- | :--- |
| **Queda de rede / lockout durante `commit-confirm`** | Watchdog Tokio no agente restaura `backup-<tx>.nft` após 60 s. | `rpcd` (`ubus`) ou watchdog POSIX restaura `/etc/config/firewall` + `fw4 reload`. | `/system/scheduler` `nm-fw-wd-<tx8>` dispara `nm-fw-rb-<tx8>` após 60 s, sem reboot. |
| **Crash/restart do agente ou queda do SSH no meio** | `pending.json` em `<state_dir>/firewall/` faz o agente reverter automaticamente ao reiniciar. | `rpcd`/subshell desacoplado já é independente da sessão SSH. | Scheduler e script moram no próprio RouterOS; erro no meio do lote dispara `:do ... on-error={ ... }` na hora. |
| **Reboot abrupto do alvo antes do `confirm`** | `/etc/nftables.d/netmonitor.nft` **só é gravado no `Confirm`** → reboot volta ao estado anterior! | No fallback, `/etc/config/firewall` já foi escrito antes de `fw4 reload` (lacuna documentada em §12). | Como RouterOS grava alterações direto na configuração persistente, um reboot antes dos 60 s mantém o scheduler `nm-fw-wd-<tx8>` salvo no disco — **ele ainda dispara após o boot** e reverte! |
| **Concorrência / edição externa (`baseStateHash`)** | Recusa com `409 Conflict` (`drift_detected`) antes de aplicar. | Recusa com `409 Conflict` + recusa se `uci changes` não vazio. | Recusa com `409 Conflict` + recusa se já existir `nm-fw-wd-*` pendente. |

---

## 10. Detecção de drift (desvio de estado)

`compute_managed_state_hash(observed)` calcula um **SHA-256 sobre JSON canônico ordenado** exclusivamente da **superfície gerenciada**, ignorando campos voláteis:

| Alvo | Incluído no `stateHash` | Excluído do `stateHash` (zero falso positivo!) |
| :--- | :--- | :--- |
| **Debian (`nftables`)** | Estrutura de `table inet netmonitor_fw` (chains, sets estáticos ordenados, regras e ordem). | `handle`, contadores (`packets`/`bytes`), timestamps, elementos dinâmicos de `nm_quick_block_{in,out}_{v4,v6}`, e todas as demais tabelas (`docker`, `fail2ban`, `wg*`). |
| **OpenWrt (`fw4/uci`)** | `defaults` (se adotado) + seções `nm_*` + seções adotadas por `externalRef`, em ordem canônica. | Contadores `nft -j`, elementos dinâmicos de `nm_qb_{in,out}_{v4,v6}`, seções externas não adotadas (`vpn_netmonitor`, `miniupnpd`). |
| **MikroTik (`RouterOS`)** | `/interface/list` + membros `nm:*`, `address-list` estáticas `nm:*`, e regras `filter`/`nat`/`raw`/`mangle` (IPv4 e IPv6) com `comment~"^nm:"` na ordem exata. | `.id` interno (`*1`), contadores `bytes`/`packets`, flags dinâmicas `D`, entradas dinâmicas de `nm-quick-block`/`nm-quick-block-egress` (com `timeout`), schedulers temporários e regras manuais do Winbox sem `nm:`. |

Quando o hash diverge:
1. `ObservedState.driftDiff` lista exatamente itens adicionados/alterados/removidos fora da central;
2. Status muda para `drift` via SSE `firewall:target_updated`;
3. O detector `config_drift` (`docs/firewall/deteccao_ameacas.md`) abre alerta oferecendo **Reconciliar** ou **Importar mudança manual**.
4. Checado sob demanda (`inspect`), obrigatoriamente antes de todo `apply` (`baseStateHash`), e em rotina periódica no líder (`Routine`, ADR 025, padrão 5 min — **nunca** polling do frontend).

---

## 11. Estratégia de testes (`AGENTS.md §4`)

Sem rede externa, sem `sleep`, `now` injetado como parâmetro (`CompileContext`), snapshots `insta` determinísticos:

### 11.1 Snapshots `insta` (nos 3 diretórios `drivers/{nftables,openwrt_fw4,mikrotik_routeros}/snapshots/`)

| Cenário | Debian (`nftables`) | OpenWrt (`uci batch`) | MikroTik (`.rsc`) |
| :--- | :--- | :--- | :--- |
| `minimal_default_policy` | Tabela `inet netmonitor_fw` sem `flush ruleset` + `management_guard`. | Batch mínimo `nm_*` + `nm_g_*`. | Regras `nm:guard:*` via âncora por ID interno + troca `nm-next`→`nm:`. |
| `multi_zone_nat_hairpin` | Zonas, `PortForward` + hairpin emulado, `Masquerade`, `Snat`, `mssClamping`. | `zone`, `forwarding`, `redirect` (`reflection='1'`), `nat`, `mtu_fix`. | `/interface/list`, `dst-nat` + hairpin `srcnat`, `masquerade`, `mangle change-mss`. |
| `mixed_v4_v6_and_service_expansion` | Sets `_v4`/`_v6`, `ServiceGroup`, `icmpTypes`, `negate`. | `ipset` `_v4`/`_v6` (+ `loadfile` > 200), expansão `nm_r_<id>_<i>`. | `/ip` + `/ipv6` `address-list` e árvores paralelas `/ip/firewall` + `/ipv6/firewall`. |
| `logging_rate_limit_and_schedule` | Subchain `log_drop_*` provando que `limit` nunca anula `drop`. | `log='1'`, `log_prefix`, `log_limit`, `weekdays`/`start_time`. | Regra `action=log limit=...` antes da regra `action=drop` + split de janela meia-noite. |
| `coexistence_and_unmanaged_preservation` | Docker `forward priority filter - 5` + bridges preservadas. | Preservação de `vpn_netmonitor` e `config include`. | Preservação de regras manuais Winbox e aviso `mikrotik_unmanaged_rules_present` / `routeros_fasttrack_detected`. |
| `expired_rules_omitted` | Regras com `expiresAt <= ctx.now` omitidas + diagnóstico. | Idem. | Idem. |

### 11.2 Fixtures de importação, segurança, dublês e integração real (`#[ignore]`)

- **Fixtures reais (`backend/crates/firewall/tests/fixtures/`):**
  - Debian: `debian12_clean_nft.json`, `debian12_docker_iptables_nft.json`, `debian12_ufw_active.json`, `debian12_firewalld.json`, `debian13_docker_nft_native.json`.
  - OpenWrt: `openwrt_2305_default_uci.txt`, `openwrt_2410_vpn_and_redirects_uci.txt`, `openwrt_2410_fw4_nft.json`, `openwrt_2102_fw3_legacy.txt`.
  - MikroTik: `routeros_715_defconf_terse.txt`, `routeros_715_fasttrack_vpn_ipv6_terse.txt`, `routeros_649_legacy_terse.txt`.
- **Testes de segurança e escape:** injeção em nomes/comentários (`'; rm -rf /`, `"; /system reboot; #`, quebras de linha, NUL) neutralizados por `escape_uci` / `escape_routeros` / sanitizador `nft`; testes de `validate_nft_script_scope` no agente; testes de `Mikrotik::failure` (erro textual com `exit_code = 0`); testes anti-lockout em `quick_block` nos 3 alvos.
- **Testes de E/S com dublês:** `FakeTransport` (OpenWrt e MikroTik — incluindo `commit-confirm`, watchdog 2 pulsos e `:do ... on-error`) e mock do canal `FirewallCall` (Debian — incluindo crash/restart do agente com `pending.json`).
- **Integração opt-in (`#[ignore]`):** containers reais Debian 12/13 (`nft -c -f`), OpenWrt 24.10 (`fw4 check`) e RouterOS CHR 7.x (mesmo modelo de `acesso_dedicado_em_equipamento_real` do ADR 016).

---

## 12. Riscos, limitações conhecidas e alternativas descartadas

### 12.1 Riscos e mitigações

| Risco | Alvo(s) | Mitigação |
| :--- | :--- | :--- |
| **`limit` na mesma regra do `drop` deixando passar pacotes excedentes** | Debian e MikroTik | Debian usa subchain `log_<verdict>_<rule8>`; MikroTik emite regra `action=log limit=...` separada imediatamente antes do `action=drop`. Provado em snapshots `insta`. |
| **Aplicação não-atômica em lote** | MikroTik | Troca em 3 passos (`nm-next` com `place-before` → remove `nm:` → renomeia) dentro de `:do { ... } on-error={ rollback }` + watchdog local no `/system/scheduler`. |
| **FastTrack mascarando contadores e `mangle`** | MikroTik | Detecção explícita no `inspect` + aviso `routeros_fasttrack_detected` na UI e na documentação do alvo. |
| **Erro silencioso do RouterOS com `exit_code = 0`** | MikroTik | Reaproveitamento da lista de marcadores textuais de erro de `dedicated_access/mikrotik.rs` em toda chamada SSH. |
| **Flash wear / RAM limitada em roteadores** | OpenWrt e MikroTik | `dry_run` e `quick_block` temporário em RAM (`nft element` / `address-list timeout`), `loadfile` fora do UCI no OpenWrt e limite de entradas GeoIP por alvo (`ipset_entry_limit_exceeded`). |
| **Docker bypassing `INPUT`** | Debian | `ProbeEnvironment` detecta Docker, gera `coexistence_docker_detected` e oferece zona `container` em `forward` (`priority filter - 5`). |
| **Reboot durante janela `commit-confirm` no fallback OpenWrt** | OpenWrt | Preferência por `ubus apply`; `fw4 check` + `managementGuard` antes do `reload`; risco documentado na UI de confirmação. |

### 12.2 Alternativas descartadas

| Alternativa | Por que foi descartada |
| :--- | :--- |
| **REST API (`/rest`) ou API binária 8728/8729 como transporte principal do MikroTik** | Já avaliadas e descartadas no [ADR 016](../adr/016-acesso-dedicado-por-chave.md): exigem usuário e senha em toda requisição (sem chave SSH/token), violando a proibição de guardar senha de equipamento no banco e impedindo rotinas 24/7. SSH com chave dedicada `ed25519` + TOFU já existe e o grupo `netmonitor` já tem todas as políticas necessárias. |
| **Usar `/system/backup load` para rollback no MikroTik** | Exige política `reboot` (explicitamente omitida do grupo `netmonitor` no ADR 016) e reinicia o roteador inteiro, derrubando a rede durante minutos. O rollback cirúrgico via `/system/script` + `/system/scheduler` reverte só as regras `nm:*` em < 1 s sem reboot. |
| **Depender apenas do Safe Mode (`Ctrl+X`) do MikroTik para `commit-confirm`** | Exige PTY SSH interativo aberto durante toda a janela de 60 s, incompatível com `DeviceIoCall::SshExec` unitário e vulnerável a desconexão da central/aba. |
| **Gerenciar Debian por `ufw` / `firewalld` ou usar `flush ruleset` global** | `ufw`/`firewalld` não estão presentes em todo Debian mínimo e dificultam sets com `timeout` e Docker; `flush ruleset` derrubaria Docker/WireGuard/Fail2ban. Tabela isolada `inet netmonitor_fw` resolve tudo de forma atômica. |
| **Implementar OpenWrt ou MikroTik como plugin Rhai ([ADR 012](../adr/012-plugins-de-dispositivo.md))** | Compilação canônica, parsing estruturado, `stateHash` de drift e snapshots `insta` precisam de tipagem forte compartilhada em Rust e não podem depender do ciclo de quarentena de plugins externos. Mantemos o mesmo `DeviceTransport` seguro. |
| **Suportar `fw3` (`iptables` legado do OpenWrt ≤ 21.02) na v1** | EOL desde 2023; dobraria a matriz de compilação/testes no OpenWrt. Detectado com segurança e bloqueado com `openwrt_legacy_fw3`. |
| **Enviar comandos shell arbitrários ao agente Debian** | Viola `AGENTS.md §7` e [ADR 011](../adr/011-agente-remoto.md). O enum fechado `Command::Firewall` + `Command::new("nft")` + `validate_nft_script_scope` garante menor privilégio. |
