import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Rótulos, ícones, tons semânticos e frases legíveis em PT-BR (DRY — UX §9).

SemanticTone targetStatusTone(FirewallTargetStatus status) {
  return switch (status) {
    FirewallTargetStatus.synced => SemanticTone.success,
    FirewallTargetStatus.drift ||
    FirewallTargetStatus.unmanaged => SemanticTone.warning,
    FirewallTargetStatus.pendingConfirm => SemanticTone.caution,
    FirewallTargetStatus.applying => SemanticTone.info,
    FirewallTargetStatus.noPermission ||
    FirewallTargetStatus.offline ||
    FirewallTargetStatus.error => SemanticTone.error,
  };
}

IconData targetKindIcon(FirewallTargetKind kind) {
  return switch (kind) {
    FirewallTargetKind.linuxAgent => Icons.dns_outlined,
    FirewallTargetKind.openwrtDevice ||
    FirewallTargetKind.mikrotikDevice => Icons.router_outlined,
  };
}

SemanticTone verdictTone(String verdict) {
  return switch (verdict.toLowerCase()) {
    'allow' || 'accept' => SemanticTone.success,
    'nat' => SemanticTone.info,
    'reject' => SemanticTone.caution,
    'drop' || 'deny' || 'block' => SemanticTone.error,
    _ => SemanticTone.secondary,
  };
}

String verdictLabel(String verdict) {
  return switch (verdict.toLowerCase()) {
    'allow' || 'accept' => 'Aceito',
    'nat' => 'NAT',
    'reject' => 'Rejeitado',
    'drop' || 'deny' || 'block' => 'Bloqueado',
    _ => verdict,
  };
}

String ruleActionLabel(String action) {
  return switch (action.toLowerCase()) {
    'accept' || 'allow' => 'Permitir',
    'reject' => 'Rejeitar',
    'drop' => 'Bloquear',
    _ => action,
  };
}

String policyLabel(String policy) {
  return switch (policy.toLowerCase()) {
    'accept' => 'Permitir',
    'reject' => 'Rejeitar',
    'drop' => 'Bloquear',
    _ => policy,
  };
}

SemanticTone policyTone(String policy, {required bool isOutput}) {
  final lower = policy.toLowerCase();
  if (isOutput) {
    return lower == 'accept' ? SemanticTone.info : SemanticTone.warning;
  }
  return lower == 'accept' ? SemanticTone.warning : SemanticTone.success;
}

String directionLabel(String direction) {
  return switch (direction.toLowerCase()) {
    'input' || 'ingress' => 'Entrada',
    'output' || 'egress' => 'Saída',
    'forward' => 'Encaminhamento',
    _ => direction,
  };
}

String ruleOriginLabel(String origin) {
  return switch (origin.toLowerCase()) {
    'wizard' => 'Assistente',
    'threat_response' => 'Ameaça',
    'imported' => 'Importada',
    'system_guard' => 'Proteção do sistema',
    _ => 'Manual',
  };
}

SemanticTone ruleOriginTone(String origin) {
  return switch (origin.toLowerCase()) {
    'system_guard' => SemanticTone.info,
    'threat_response' => SemanticTone.error,
    'wizard' => SemanticTone.primary,
    'imported' => SemanticTone.secondary,
    _ => SemanticTone.secondary,
  };
}

SemanticTone diagnosticTone(String severity) {
  return switch (severity.toLowerCase()) {
    'blocker' || 'error' => SemanticTone.error,
    'warning' => SemanticTone.warning,
    _ => SemanticTone.info,
  };
}

String diagnosticTitle(String code) {
  return switch (code) {
    'openwrt_legacy_fw3' => 'OpenWrt fw3 legado não suportado',
    'openwrt_uncommitted_uci_changes' => 'Alterações UCI não comitadas',
    'openwrt_redirect_missing_dest_zone' =>
      'Port Forward sem zona de destino (destZone)',
    'agent_isolated_netns' => 'Agente em container bridge isolado',
    'agent_missing_cap_net_admin' => 'Agente sem permissão CAP_NET_ADMIN',
    'management_guard_violation' => 'Regra conflita com Proteção Anti-Lockout',
    'coexistence_manager_active' => 'Outro gerenciador de firewall ativo',
    'coexistence_iptables_legacy_active' => 'Regras iptables-legacy detectadas',
    'coexistence_docker_detected' => 'Docker detectado (chains preservadas)',
    'mikrotik_unmanaged_rules_present' =>
      'Regras manuais do Winbox preservadas',
    'routeros_dry_run_static_only' => 'Validação estática (RouterOS)',
    'routeros_non_atomic_apply' => 'Aplicação ordenada com rollback agendado',
    'routeros_legacy_v6_limited' => 'RouterOS 6.x com suporte limitado',
    'routeros_fasttrack_detected' => 'FastTrack ativo no RouterOS',
    'routeros_ipv6_disabled' => 'Pacote IPv6 desativado no RouterOS',
    'ipset_entry_limit_exceeded' => 'Limite de entradas do conjunto excedido',
    'unsupported_geoip_database' => 'Base GeoIP indisponível',
    'unsupported_mac_in_output' => 'Filtro por MAC não suportado em Saída',
    'unsupported_schedule_timezone' => 'Fuso horário do agendamento',
    'unsupported_fqdn_static_only' => 'Hostname resolvido estaticamente',
    'openwrt_zone_interface_unresolved' =>
      'Interface fora de rede lógica UCI (list device)',
    'openwrt_established_always_on' =>
      'ESTABLISHED/RELATED sempre ativo no fw4',
    'openwrt_loopback_always_on' => 'Loopback sempre permitido no fw4',
    'service_group_expanded' => 'Grupo de serviços expandido',
    'ipset_mixed_family_split' => 'Grupo IPv4+IPv6 dividido automaticamente',
    'nat_reflection_emulated' => 'Hairpin NAT emulado',
    'management_guard_injected' => 'Proteção Anti-Lockout inserida',
    'rule_expired_omitted' => 'Regra expirada omitida',
    'drift_detected' => 'Alterações externas detectadas (drift)',
    _ => code,
  };
}

/// Metadados de apresentação dos 8 tipos de ameaça (`deteccao_ameacas.md`).
@immutable
class ThreatKindMeta {
  const ThreatKindMeta({
    required this.title,
    required this.icon,
    required this.tone,
    required this.primaryActionLabel,
  });

  final String title;
  final IconData icon;
  final SemanticTone tone;
  final String primaryActionLabel;
}

ThreatKindMeta threatKindMeta(String threatKind) {
  return switch (threatKind) {
    'port_scan' => const ThreatKindMeta(
      title: 'Varredura de portas',
      icon: Icons.radar,
      tone: SemanticTone.warning,
      primaryActionLabel: 'Bloquear IP (24h)',
    ),
    'brute_force' => const ThreatKindMeta(
      title: 'Tentativa de força bruta',
      icon: Icons.password_outlined,
      tone: SemanticTone.error,
      primaryActionLabel: 'Bloquear IP (24h)',
    ),
    'flood_ddos' => const ThreatKindMeta(
      title: 'Sobrecarga / Flood',
      icon: Icons.bolt_outlined,
      tone: SemanticTone.error,
      primaryActionLabel: 'Bloquear origem',
    ),
    'unusual_destination' => const ThreatKindMeta(
      title: 'Destino incomum / reputação',
      icon: Icons.public_off_outlined,
      tone: SemanticTone.warning,
      primaryActionLabel: 'Bloquear saída (24h)',
    ),
    'hourly_baseline_deviation' => const ThreatKindMeta(
      title: 'Desvio do padrão horário',
      icon: Icons.trending_up,
      tone: SemanticTone.warning,
      primaryActionLabel: 'Ver tráfego filtrado',
    ),
    'new_exposed_service' => const ThreatKindMeta(
      title: 'Novo serviço exposto na WAN',
      icon: Icons.lock_open_outlined,
      tone: SemanticTone.warning,
      primaryActionLabel: 'Aprovar serviço',
    ),
    'config_drift' => const ThreatKindMeta(
      title: 'Regras alteradas fora do sistema',
      icon: Icons.difference_outlined,
      tone: SemanticTone.warning,
      primaryActionLabel: 'Revisar drift',
    ),
    'suspicious_egress_beacon' => const ThreatKindMeta(
      title: 'Comunicação periódica suspeita',
      icon: Icons.cell_tower,
      tone: SemanticTone.error,
      primaryActionLabel: 'Bloquear destino',
    ),
    _ => const ThreatKindMeta(
      title: 'Ameaça de firewall',
      icon: Icons.gpp_maybe_outlined,
      tone: SemanticTone.warning,
      primaryActionLabel: 'Inspecionar',
    ),
  };
}

/// Gera uma frase legível em português para uma regra canônica (Modo Básico).
String describeFirewallRule(FirewallRule rule) {
  final action = ruleActionLabel(rule.action);
  final serviceDesc = describeServiceMatch(rule.service);
  final srcDesc = rule.src.isAny
      ? (rule.srcZone != null
            ? 'zona ${rule.srcZone!.toUpperCase()}'
            : 'qualquer origem')
      : '${rule.src.negate ? 'exceto ' : ''}${_describeAddressMatch(rule.src)}';
  final dstDesc = rule.dest.isAny
      ? (rule.destZone != null
            ? 'zona ${rule.destZone!.toUpperCase()}'
            : 'este alvo')
      : '${rule.dest.negate ? 'exceto ' : ''}${_describeAddressMatch(rule.dest)}';
  final dir = directionLabel(rule.direction).toLowerCase();

  final parts = <String>[
    '$action $serviceDesc ($dir)',
    'de $srcDesc para $dstDesc',
  ];
  if (rule.expiresAt != null && rule.expiresAt!.isNotEmpty) {
    final dt = DateTime.tryParse(rule.expiresAt!);
    if (dt != null) {
      parts.add('expira em ${formatShortDateTime(dt)}');
    }
  }
  return parts.join(' · ');
}

String describeServiceMatch(FirewallServiceMatch service) {
  final prefix = service.negate ? 'exceto ' : '';
  if (service.groupIds.isNotEmpty) {
    return '$prefix${service.groupIds.join(', ')}';
  }
  final proto = service.proto.toUpperCase();
  if (service.icmpTypes.isNotEmpty) {
    return '$prefix$proto (${service.icmpTypes.join(', ')})';
  }
  if (service.ports.isNotEmpty) {
    final ports = service.ports.join(', ');
    return proto == 'ANY' ? '$prefix porta(s) $ports' : '$prefix$ports/$proto';
  }
  return proto == 'ANY' ? '${prefix}qualquer serviço' : '$prefix$proto';
}

String _describeAddressMatch(FirewallAddressMatch match) {
  final items = <String>[
    ...match.groupIds.map((g) => 'grupo $g'),
    ...match.entries.map(
      (e) => e.kind == 'country' ? 'país ${e.value}' : e.value,
    ),
  ];
  if (items.isEmpty) return 'qualquer endereço';
  if (items.length <= 2) return items.join(', ');
  return '${items.take(2).join(', ')} (+${items.length - 2})';
}

/// Formata o tempo restante de expiração de um bloqueio rápido.
String formatExpiryCountdown(String? expiresAtIso, {DateTime? now}) {
  if (expiresAtIso == null || expiresAtIso.isEmpty) return 'Permanente';
  final expires = DateTime.tryParse(expiresAtIso);
  if (expires == null) return expiresAtIso;
  final current = now ?? DateTime.now();
  final diff = expires.difference(current);
  if (diff.isNegative || diff.inSeconds == 0) return 'Expirado';
  return 'Expira em ${formatTimeSpan(current, expires)}';
}

/// Formata a fonte e a cadência da coleta ao vivo no cabeçalho do mapa.
String describeTrafficSource(FirewallTrafficSnapshot snapshot) {
  final secs = (snapshot.sampleIntervalMs / 1000).round().clamp(1, 60);
  if (snapshot.driverKind == FirewallDriverKind.mikrotikRouterOs) {
    return snapshot.capabilities.trafficFlow
        ? 'MikroTik Traffic Flow · ${secs}s'
        : 'MikroTik conexões · ${secs}s';
  }
  if (snapshot.driverKind == FirewallDriverKind.openwrtFw4) {
    return snapshot.capabilities.nlbwmon
        ? 'OpenWrt fw4 + nlbwmon · ${secs}s'
        : 'OpenWrt fw4 · ${secs}s';
  }
  return 'Conntrack + nft · ${secs}s';
}

/// Presets locais de fallback para a experiência básica caso a API retorne vazio.
const List<FirewallPreset> kFallbackFirewallPresets = <FirewallPreset>[
  FirewallPreset(
    id: 'web-server-safe',
    title: 'Servidor Web seguro',
    description:
        'Libera HTTP (80) e HTTPS (443), mantém SSH restrito pelo Anti-Lockout e bloqueia o restante da entrada.',
    recommendedFor: <String>['debian_nftables'],
    defaultsOverride: FirewallDefaultPolicies(input: 'drop', forward: 'drop'),
    rules: <FirewallRule>[
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000001',
        name: 'Permitir HTTP (80/TCP)',
        priority: 100,
        direction: 'input',
        service: FirewallServiceMatch(proto: 'tcp', ports: <String>['80']),
        action: 'accept',
        origin: 'wizard',
        wizardTemplate: 'web-server-safe',
      ),
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000002',
        name: 'Permitir HTTPS (443/TCP)',
        priority: 110,
        direction: 'input',
        service: FirewallServiceMatch(proto: 'tcp', ports: <String>['443']),
        action: 'accept',
        origin: 'wizard',
        wizardTemplate: 'web-server-safe',
      ),
    ],
  ),
  FirewallPreset(
    id: 'docker-host-protected',
    title: 'Servidor Docker protegido',
    description:
        'Preserva as chains do Docker na tabela isolada e restringe o acesso direto ao host.',
    recommendedFor: <String>['debian_nftables'],
    defaultsOverride: FirewallDefaultPolicies(input: 'drop', forward: 'drop'),
    rules: <FirewallRule>[
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000003',
        name: 'Permitir Proxy HTTPS (443/TCP)',
        priority: 100,
        direction: 'input',
        service: FirewallServiceMatch(proto: 'tcp', ports: <String>['443']),
        action: 'accept',
        origin: 'wizard',
        wizardTemplate: 'docker-host-protected',
      ),
    ],
  ),
  FirewallPreset(
    id: 'openwrt-router-safe',
    title: 'Roteador OpenWrt seguro',
    description:
        'Entrada WAN bloqueada, proteção contra SYN flood, ping essencial controlado e saída LAN preservada.',
    recommendedFor: <String>['openwrt_fw4'],
    defaultsOverride: FirewallDefaultPolicies(
      input: 'drop',
      forward: 'drop',
      synFlood: true,
      dropInvalid: true,
    ),
    rules: <FirewallRule>[
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000004',
        name: 'Permitir Ping limitado (ICMP)',
        priority: 100,
        direction: 'input',
        srcZone: 'wan',
        service: FirewallServiceMatch(
          proto: 'icmp',
          icmpTypes: <String>['echo-request'],
        ),
        action: 'accept',
        rateLimit: FirewallRateLimit(rate: 10, unit: 'second'),
        origin: 'wizard',
        wizardTemplate: 'openwrt-router-safe',
      ),
    ],
  ),
  FirewallPreset(
    id: 'mikrotik-router-safe',
    title: 'Roteador MikroTik seguro',
    description:
        'Entrada WAN bloqueada, Winbox/SSH/API restritos à LAN/VPN, regras manuais do Winbox preservadas e proteção anti-scan.',
    recommendedFor: <String>['mikrotik_routeros'],
    defaultsOverride: FirewallDefaultPolicies(
      input: 'drop',
      forward: 'drop',
      dropInvalid: true,
    ),
    rules: <FirewallRule>[
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000005',
        name: 'Permitir Winbox pela LAN (8291/TCP)',
        priority: 100,
        direction: 'input',
        srcZone: 'lan',
        service: FirewallServiceMatch(proto: 'tcp', ports: <String>['8291']),
        action: 'accept',
        origin: 'wizard',
        wizardTemplate: 'mikrotik-router-safe',
      ),
    ],
  ),
  FirewallPreset(
    id: 'vpn-wireguard-monitor',
    title: 'Liberar monitoramento via VPN WireGuard',
    description:
        'Permite ICMP (ping) e SNMP (161/UDP) vindos da interface/zona VPN WireGuard para monitoramento pela central.',
    recommendedFor: <String>[
      'debian_nftables',
      'openwrt_fw4',
      'mikrotik_routeros',
    ],
    rules: <FirewallRule>[
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000006',
        name: 'Permitir ICMP pela VPN',
        priority: 90,
        direction: 'input',
        srcZone: 'vpn',
        service: FirewallServiceMatch(proto: 'icmp'),
        action: 'accept',
        origin: 'wizard',
        wizardTemplate: 'vpn-wireguard-monitor',
      ),
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000007',
        name: 'Permitir SNMP pela VPN (161/UDP)',
        priority: 95,
        direction: 'input',
        srcZone: 'vpn',
        service: FirewallServiceMatch(proto: 'udp', ports: <String>['161']),
        action: 'accept',
        origin: 'wizard',
        wizardTemplate: 'vpn-wireguard-monitor',
      ),
    ],
  ),
  FirewallPreset(
    id: 'emergency-lockdown',
    title: 'Modo emergência (trancar entrada WAN)',
    description:
        'Bloqueia todas as novas conexões de entrada pela WAN preservando Anti-Lockout e conexões já estabelecidas.',
    recommendedFor: <String>[
      'debian_nftables',
      'openwrt_fw4',
      'mikrotik_routeros',
    ],
    defaultsOverride: FirewallDefaultPolicies(
      input: 'drop',
      forward: 'drop',
      dropInvalid: true,
      allowEstablished: true,
    ),
    rules: <FirewallRule>[
      FirewallRule(
        id: '10000000-0000-4000-8000-000000000008',
        name: 'Bloquear novas entradas WAN (emergência)',
        priority: 50,
        direction: 'input',
        srcZone: 'wan',
        action: 'drop',
        log: FirewallRuleLogConfig(enabled: true, rateLimitPerMin: 60),
        origin: 'wizard',
        wizardTemplate: 'emergency-lockdown',
      ),
    ],
  ),
];
