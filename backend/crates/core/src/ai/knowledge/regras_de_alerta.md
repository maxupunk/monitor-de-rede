# Regras de alerta — funcionamento e criação

## Como um alerta nasce
1. Cada checagem (monitor, coleta SNMP, túnel VPN, padrão de log) publica **fatos** com nomes fixos (`latencyMs`, `status`, `cpuUsagePercent`...).
2. Cada **regra** ativa cujo escopo cobre o alvo compara um fato: `{field, operator, value}`.
3. Condição verdadeira por `duration_seconds` seguidos → abre um **alerta** (`alert_events`) ligado à regra (`alert_rule_id`) e ao alvo (`scope_key`: `monitor:12`, `interface:34`, `vpn_peer:7`). Um alvo tem no máximo um alerta aberto por regra.
4. Notifica pelos canais configurados (Web Push, Telegram, Discord, webhook), respeitando silêncio, janela de manutenção e cooldown.

## Ciclo de vida
- `active` → `acknowledged` (alguém está ciente) ou `silenced` (sem notificar por N min).
- Alvo voltou ao normal → `recovering` durante `recovery_window_seconds`; recaída volta a `active`; sem recaída → `resolved`.
- Recaídas ≥ `flap_threshold` dentro de `flap_window_seconds` → `flapping` (instável crônico, notifica uma vez só).

## Campos da regra
- `name` (obrigatório) e `severity`: `critical`, `warning` (padrão) ou `info`.
- Escopo: `device_id`, `monitor_id` e/ou `site_id`. Nenhum = **global** (vale para todo o parque). Prefira escopo específico para limiares que dependem do equipamento.
- `duration_seconds`: quanto tempo a condição precisa se manter (0 = dispara na primeira amostra). Use 60–300 s para evitar alarme por pico isolado.
- `recovery_window_seconds`: estabilidade exigida antes de resolver (0 = resolve na primeira amostra boa).
- `flap_threshold` / `flap_window_seconds`: detecção de oscilação (0 = desligada; janela padrão 900 s).
- `notification_cooldown_seconds`: intervalo mínimo entre notificações do mesmo par regra/alvo.
- `inhibit_when_parent_down`: não notificar se o equipamento pai já está em alerta (evita avalanche atrás de um uplink caído).

## Operadores
`eq`, `neq`, `gt`, `gte`, `lt`, `lte` (números ou textos numéricos) e `contains` (texto).

## Fatos (condition.field)
- Monitor: `status` (`up`|`down`|`warning`|`unknown`), `latencyMs`, `packetLoss` (%), `statusCode` (HTTP), `durationMs`, `connectTimeMs`, `resolutionTimeMs` (DNS), `reachabilityCause`.
- SNMP pontual do monitor: `ifOperStatus` (1 up, 2 down), `ifSpeed`, `snmpUptime`, `inBps`, `outBps`.
- Saúde do equipamento: `cpuUsagePercent`, `memoryUsedPercent`, `storageUsedPercent` (0–100), `loadAverage1m`.
- Interfaces SNMP: `interfaceName`, `interfaceOperStatus`, `interfaceStatusTransition` (`up_to_down`|`down_to_up`), `interfaceSpeedBps`, `interfaceSpeedTransition` (`downgrade`|`upgrade`), `interfaceSpeedDropPercent`.
- Túneis VPN: `vpnPeerName`, `vpnPeerStatus` (`connected`|`unstable`|`disconnected`|`awaiting`), `vpnStatusTransition` (`connected_to_disconnected`|`connected_to_unstable`|`reconnected`), `vpnSecondsSinceActivity`.
- Aparelhos Wi-Fi vigiados (câmeras, IoT — só quem foi marcado como vigiado): `wifiClientName`, `wifiClientStatus` (`connected`|`offline`), `wifiClientOfflineSeconds` (há quanto tempo não aparece em nenhum roteador), `wifiClientSignalDbm`, `wifiClientHealth` (`healthy`|`fair`|`high_retries`|`critical`|`power_save`).
- Roaming Wi-Fi (qualquer aparelho): `wifiRoamStatus` (`ping_pong`|`stable` — trocas de AP demais na janela das Configurações de Wi-Fi, padrão 4 em 10 min), `wifiRoamCount` (trocas na janela).
- Vulnerabilidades nas imagens do registry (versão mais recente de cada repositório, já sem as exceções aceitas): `imageVulnCritical`, `imageVulnHigh` (quantas em aberto). As regras `image_vulnerability_critical`/`image_vulnerability_high` nascem sozinhas na primeira vulnerabilidade; a severidade mínima que vira alerta é ajuste do registry (Configurações › Notificações). Resolver é publicar uma versão corrigida (recompilar sem cache costuma trazer o pacote novo) ou aceitar o risco com uma exceção no Registry › Vulnerabilidades.
- Logs (syslog): `logPatternKey`, `logMatchCount` (ocorrências na janela), `logWindowSeconds`, `logSeverity` (0 = emergência … 7 = debug), `logMessage`.
- Anomalia estatística (comparação com o normal do próprio alvo): `latencyZScore`, `latencyDeviationPercent`, `latencyUpperBandMs`, `packetLossZScore`, `packetLossDeviationPercent`, `uptimeZScore`, `uptimeDeviationPercent`, `syslogVolumeZScore`, `trafficInZScore`, `trafficOutZScore`. Z-score ≥ 3 é um desvio forte.
- Firewall e segurança (ADR 036): `firewallThreatKind`, `firewallThreatScore`, `firewallScanPorts` (portas distintas bloqueadas na janela), `firewallBruteAttempts` (tentativas de força bruta), `firewallFloodPps` (pacotes descartados por segundo), `firewallConntrackPct` (% da tabela conntrack ocupada), `firewallBaselineZScore` (desvio horário de tráfego), `firewallExposedPort` (nova porta exposta em WAN), `firewallDriftChanges` (alterações fora do NetMonitor), `firewallBeaconScore` (score de comunicação periódica suspeita), `firewallReputationHit` (acertos em feeds públicos de reputação).

## Receitas
- Host fora do ar: `status eq "down"`, duração 60 s, `critical`.
- Latência alta: `latencyMs gt 150`, duração 120 s, `warning`, no dispositivo.
- Perda de pacotes: `packetLoss gte 20`, duração 120 s, `warning`.
- CPU alta: `cpuUsagePercent gte 90`, duração 300 s, `warning`.
- Disco cheio: `storageUsedPercent gte 90`, `critical`.
- Uplink caiu: `interfaceStatusTransition eq "up_to_down"`, `critical`.
- Link renegociou mais lento: `interfaceSpeedTransition eq "downgrade"`, `warning`.
- Túnel VPN caiu: `vpnStatusTransition eq "connected_to_disconnected"`, `critical`.
- Latência fora do normal: `latencyZScore gte 3`, duração 300 s, `info`.
- Site HTTP com erro: `statusCode gte 500`, `critical`.
- Imagem com CVE crítica: `imageVulnCritical gte 1`, `critical` (já vem pronta).

## Diagnosticar de onde vem um alerta
1. `explain_alert` com o `alert_id`: traz a regra que disparou (condição, janelas, escopo), o alvo exato (equipamento, monitor, interface ou túnel VPN), os fatos/métricas reais que casaram a condição, disparos nas últimas 24 h e outros alertas em aberto no mesmo equipamento.
2. Regra ruidosa (muitos disparos nas 24h, duração curta)? Sugira aumentar `duration_seconds`, `recovery_window_seconds` ou ligar o flapping (`flap_threshold`) — evite sugerir apagar regras legítimas apenas por ruído passageiro.
3. Problema real? Siga com diagnóstico de causa raiz (`analyze_root_cause`), linha do tempo (`get_incident_timeline`) e testes ativos no alvo (ping, traceroute, portas).
4. Alvo em manutenção programada? Proponha janela de manutenção (`create_maintenance_window`).

## Criar, ativar/desativar e excluir pela IA
- `create_alert_rule`, `toggle_alert_rule` e `delete_alert_rule` **sempre pedem confirmação do usuário no chat**.
- **Criar regra**: antes de criar, use `list_alert_rules` para verificar se já existe regra similar para o escopo e garanta que `field` pertença ao vocabulário oficial.
- **Desativar regra**: use `toggle_alert_rule` com `enabled: false`. Quando o objetivo do usuário é apenas parar de receber notificações ou silenciar a regra indefinidamente, **desativar preserva o histórico de alertas e auditoria**.
- **Excluir regra**: use `delete_alert_rule` (aceita `rule_id` ou `alert_id`). **Excluir apaga também todo o histórico de alertas da regra** (deleção em cascata no banco). Sempre alerte o usuário sobre a perda do histórico e ofereça desativar antes de proceder.

