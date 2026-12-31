import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_quick_block_popover.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

bool isFirewallThreatAlert(AlertActionTarget target) {
  final eventType = target.data?['eventType']?.toString();
  return eventType == 'firewall_threat' || target.data?['threatKind'] != null;
}

/// Resolve o IP alvo para bloqueio rápido em um alerta de ameaça do Firewall (DRY).
/// Para ameaças de saída (`unusual_destination`, `suspicious_egress_beacon`),
/// prioriza `destIp` (destino externo) em vez de `sourceIp` (host interno na LAN).
String? firewallAlertBlockableIp(Map<String, dynamic>? data) {
  final threatKind = data?['threatKind']?.toString() ?? '';
  if (threatKind == 'unusual_destination' ||
      threatKind == 'suspicious_egress_beacon') {
    return data?['destIp']?.toString() ?? data?['sourceIp']?.toString();
  }
  return data?['sourceIp']?.toString() ?? data?['destIp']?.toString();
}

/// Resolve a direção (`ingress` | `egress`) do bloqueio rápido para um alerta (DRY).
String firewallAlertBlockDirection(Map<String, dynamic>? data) {
  final threatKind = data?['threatKind']?.toString() ?? '';
  if (threatKind == 'unusual_destination' ||
      threatKind == 'suspicious_egress_beacon') {
    return 'egress';
  }
  return 'ingress';
}

String? _blockableIpOf(AlertActionTarget target) =>
    firewallAlertBlockableIp(target.data);

String _directionOf(AlertActionTarget target) =>
    firewallAlertBlockDirection(target.data);

/// Resolve se o alerta sugere aplicação em toda a frota (`allowFleetApply`) — DRY.
bool alertAllowFleetApply(Map<String, dynamic>? data) {
  final raw = data?['suggestedActions'];
  if (raw is List) {
    for (final item in raw) {
      if (item is Map && item['kind'] == 'quick_block_ip') {
        if (parseBool(item['allowFleetApply'])) return true;
      }
    }
  }
  return data?['threatKind'] == 'port_scan';
}

/// Ações de alerta registradas em `core_area.dart` (`AlertActionContribution`).
List<AlertActionContribution> buildFirewallAlertActions() =>
    <AlertActionContribution>[
      AlertActionContribution(
        id: 'firewall-quick-block',
        area: ProductArea.core,
        icon: Icons.block,
        tone: SemanticTone.error,
        label: (target) {
          final ip = _blockableIpOf(target);
          return ip != null && ip.isNotEmpty ? 'Bloquear $ip' : 'Bloquear IP';
        },
        appliesTo: (target) {
          if (!isFirewallThreatAlert(target)) return false;
          final ip = _blockableIpOf(target);
          return ip != null && ip.isNotEmpty;
        },
        onPressed: (context, ref, target) async {
          final isAdmin = ref.read(authProvider).isAdmin;
          if (!isAdmin) {
            ScaffoldMessenger.of(context).showSnackBar(
              const SnackBar(
                content: Text(
                  'Apenas administradores podem aplicar bloqueios no Firewall.',
                ),
              ),
            );
            return;
          }
          final targetId = parseIntOrNull(target.data?['targetId']) ?? 0;
          final targetName =
              target.data?['targetName']?.toString() ?? 'Alvo #$targetId';
          final ip = _blockableIpOf(target);
          if (targetId <= 0 || ip == null || ip.isEmpty) return;

          final threatsNotifier = ref.read(firewallThreatsProvider.notifier);
          final res = await showFirewallQuickBlockSheet(
            context: context,
            targetId: targetId,
            targetName: targetName,
            initialCidr: ip,
            initialDirection: _directionOf(target),
            initialReason: target.title,
            sourceAlertId: target.alertId,
            allowFleetApply: alertAllowFleetApply(target.data),
          );
          if (!context.mounted || res == null || !res.ok) return;
          final created = res.createdBlock;
          final blockedCidr = created?.cidr ?? ip;
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                res.blockedTargets > 1
                    ? '$blockedCidr bloqueado em ${res.blockedTargets} alvos.'
                    : '$blockedCidr bloqueado em $targetName.',
              ),
              action: created == null
                  ? null
                  : SnackBarAction(
                      label: 'Desfazer',
                      onPressed: () {
                        threatsNotifier.revokeQuickBlock(
                          created.targetId > 0 ? created.targetId : targetId,
                          created.id,
                        );
                      },
                    ),
            ),
          );
        },
      ),
      AlertActionContribution(
        id: 'firewall-view-traffic',
        area: ProductArea.core,
        icon: Icons.hub_outlined,
        tone: SemanticTone.info,
        label: (_) => 'Ver no mapa',
        appliesTo: isFirewallThreatAlert,
        onPressed: (context, _, target) {
          final targetId = parseIntOrNull(target.data?['targetId']);
          final ip = _blockableIpOf(target);
          final params = <String>[
            if (targetId != null) 'target=$targetId',
            if (ip != null && ip.isNotEmpty)
              'filterIp=${Uri.encodeQueryComponent(ip)}',
          ];
          final qs = params.isEmpty ? '' : '?${params.join('&')}';
          context.go('/firewall/traffic$qs');
        },
      ),
      AlertActionContribution(
        id: 'firewall-review-drift',
        area: ProductArea.core,
        icon: Icons.difference_outlined,
        tone: SemanticTone.warning,
        label: (_) => 'Revisar drift',
        appliesTo: (target) =>
            isFirewallThreatAlert(target) &&
            target.data?['threatKind'] == 'config_drift',
        onPressed: (context, _, target) {
          final targetId = parseIntOrNull(target.data?['targetId']);
          final suffix = targetId != null
              ? '?target=$targetId&action=drift'
              : '?action=drift';
          context.go('/firewall/rules$suffix');
        },
      ),
      AlertActionContribution(
        id: 'firewall-approve-service',
        area: ProductArea.core,
        icon: Icons.verified_outlined,
        tone: SemanticTone.success,
        label: (_) => 'Aprovar serviço',
        appliesTo: (target) =>
            isFirewallThreatAlert(target) &&
            target.data?['threatKind'] == 'new_exposed_service',
        onPressed: (context, ref, target) async {
          if (!ref.read(authProvider).isAdmin) {
            ScaffoldMessenger.of(context).showSnackBar(
              const SnackBar(
                content: Text('Apenas administradores podem aprovar serviços.'),
              ),
            );
            return;
          }
          final targetId = parseIntOrNull(target.data?['targetId']);
          final port = parseIntOrNull(target.data?['destPort']);
          final proto = target.data?['proto']?.toString() ?? 'tcp';
          if (targetId == null || port == null) return;
          final ok = await ref
              .read(firewallThreatsProvider.notifier)
              .approveKnownService(
                targetId: targetId,
                port: port,
                proto: proto,
                notes: target.title,
              );
          if (!context.mounted) return;
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                ok
                    ? 'Serviço :$port/$proto marcado como conhecido.'
                    : 'Não foi possível aprovar o serviço.',
              ),
            ),
          );
        },
      ),
    ];
