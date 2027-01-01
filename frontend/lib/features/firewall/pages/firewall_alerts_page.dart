import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_dialogs.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_alert_actions.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_quick_block_popover.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_reputation_feeds_card.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aba Ameaças e Alertas do Firewall (`/firewall/alerts`).
class FirewallAlertsPage extends ConsumerStatefulWidget {
  const FirewallAlertsPage({super.key});

  @override
  ConsumerState<FirewallAlertsPage> createState() => _FirewallAlertsPageState();
}

class _FirewallAlertsPageState extends ConsumerState<FirewallAlertsPage> {
  int _section = 0; // 0=ameacas, 1=servicos e supressoes, 2=geoip e reputacao
  int? _loadedServicesTargetId;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_loadInitial);
  }

  Future<void> _loadInitial() async {
    if (!mounted) return;
    await Future.wait<void>(<Future<void>>[
      ref.read(alertsProvider.notifier).fetchActiveAlerts(),
      ref.read(firewallThreatsProvider.notifier).fetchSuppressions(),
      ref.read(firewallThreatsProvider.notifier).fetchReputationFeeds(),
      ref.read(firewallThreatsProvider.notifier).fetchGeoIpStatus(),
    ]);
  }

  void _ensureKnownServicesLoaded(int? targetId) {
    if (targetId == null || _loadedServicesTargetId == targetId) return;
    _loadedServicesTargetId = targetId;
    Future<void>.microtask(() {
      if (!mounted) return;
      ref.read(firewallThreatsProvider.notifier).fetchKnownServices(targetId);
    });
  }

  bool _isFirewallAlert(AlertEvent alert) {
    final data = alert.data;
    if (data == null) return false;
    return data['eventType'] == 'firewall_threat' || data['threatKind'] != null;
  }

  Future<void> _quickBlockFromAlert(AlertEvent alert) async {
    final data = alert.data ?? const <String, dynamic>{};
    final targetId = parseIntOrNull(data['targetId']) ?? 0;
    final targetName = data['targetName']?.toString() ?? 'Alvo #$targetId';
    final ip = firewallAlertBlockableIp(data) ?? '';
    if (targetId <= 0 || ip.isEmpty) return;

    final threatsNotifier = ref.read(firewallThreatsProvider.notifier);
    final res = await showFirewallQuickBlockSheet(
      context: context,
      targetId: targetId,
      targetName: targetName,
      initialCidr: ip,
      initialDirection: firewallAlertBlockDirection(data),
      initialReason: alert.title,
      sourceAlertId: alert.id,
      allowFleetApply: alertAllowFleetApply(data),
    );
    if (!mounted || res == null || !res.ok) return;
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
  }

  Future<void> _approveServiceFromAlert(AlertEvent alert) async {
    final data = alert.data ?? const <String, dynamic>{};
    final targetId = parseIntOrNull(data['targetId']);
    final port = parseIntOrNull(data['destPort']);
    final proto = data['proto']?.toString() ?? 'tcp';
    if (targetId == null || port == null) return;
    final ok = await ref
        .read(firewallThreatsProvider.notifier)
        .approveKnownService(
          targetId: targetId,
          port: port,
          proto: proto,
          notes: alert.title,
        );
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          ok
              ? 'Serviço :$port/$proto aprovado como conhecido.'
              : ref.read(firewallThreatsProvider).error ??
                    'Erro ao aprovar serviço.',
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final targetsState = ref.watch(firewallTargetsProvider);
    final selectedTargetId = targetsState.selectedTargetId;
    _ensureKnownServicesLoaded(selectedTargetId);

    final auth = ref.watch(authProvider);
    final isAdmin = auth.isAdmin;
    final canTriage = isAdmin || auth.user?.role == UserRole.operator;
    final alertsState = ref.watch(alertsProvider);
    final threatsState = ref.watch(firewallThreatsProvider);

    final firewallAlerts = alertsState.activeAlerts
        .where((a) {
          if (!_isFirewallAlert(a)) return false;
          if (selectedTargetId == null) return true;
          return parseIntOrNull(a.data?['targetId']) == selectedTargetId;
        })
        .toList(growable: false);

    final visibleSuppressions = selectedTargetId == null
        ? threatsState.suppressions
        : threatsState.suppressions
              .where(
                (s) => s.targetId == null || s.targetId == selectedTargetId,
              )
              .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        AppTabBar(
          selectedIndex: _section,
          onSelected: (i) => setState(() => _section = i),
          tabs: <AppTabItem>[
            AppTabItem(
              label: 'Ameaças ativas',
              icon: Icons.gpp_maybe_outlined,
              count: firewallAlerts.length,
              countTone: firewallAlerts.isNotEmpty
                  ? SemanticTone.error
                  : SemanticTone.success,
            ),
            AppTabItem(
              label: 'Serviços conhecidos e exceções',
              icon: Icons.verified_outlined,
              count: visibleSuppressions.length,
            ),
            const AppTabItem(
              label: 'GeoIP e reputação',
              icon: Icons.public_outlined,
            ),
          ],
        ),
        const SizedBox(height: 12),
        if (_section == 0)
          _buildAlertsList(
            context,
            alertsState: alertsState,
            threatsState: threatsState,
            firewallAlerts: firewallAlerts,
            isAdmin: isAdmin,
            canTriage: canTriage,
          )
        else if (_section == 1)
          _buildServicesAndSuppressions(
            context,
            selectedTargetId: selectedTargetId,
            threatsState: threatsState,
            visibleSuppressions: visibleSuppressions,
            isAdmin: isAdmin,
          )
        else
          const FirewallReputationFeedsCard(),
      ],
    );
  }

  Widget _buildAlertsList(
    BuildContext context, {
    required AlertsState alertsState,
    required FirewallThreatsState threatsState,
    required List<AlertEvent> firewallAlerts,
    required bool isAdmin,
    required bool canTriage,
  }) {
    final alertsError = alertsState.error;
    final threatsError = threatsState.error;
    if (alertsError != null &&
        alertsError.isNotEmpty &&
        firewallAlerts.isEmpty) {
      return ErrorStateView(
        message: alertsError,
        onRetry: () => ref.read(alertsProvider.notifier).fetchActiveAlerts(),
      );
    }
    if (alertsState.loading && firewallAlerts.isEmpty) {
      return const LoadingStateView(
        message: 'Carregando ameaças ativas do Firewall...',
      );
    }
    if (firewallAlerts.isEmpty) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (threatsError != null && threatsError.isNotEmpty) ...<Widget>[
            InlineErrorPanel(message: threatsError, onRetry: _loadInitial),
            const SizedBox(height: 12),
          ],
          EmptyStateView(
            icon: Icons.verified_user_outlined,
            tone: SemanticTone.success,
            title: 'Nenhuma ameaça ativa no Firewall',
            description:
                'Varreduras de porta, força bruta, floods, desvios de baseline e '
                'drift de regras aparecerão aqui em tempo real.',
            action: OutlinedButton(
              onPressed: () => context.go('/alerts'),
              child: const Text('Abrir Central de Alertas'),
            ),
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (alertsError != null && alertsError.isNotEmpty) ...<Widget>[
          InlineErrorPanel(
            message: alertsError,
            onRetry: () =>
                ref.read(alertsProvider.notifier).fetchActiveAlerts(),
          ),
          const SizedBox(height: 10),
        ],
        if (threatsError != null && threatsError.isNotEmpty) ...<Widget>[
          InlineErrorPanel(message: threatsError, onRetry: _loadInitial),
          const SizedBox(height: 10),
        ],
        for (final alert in firewallAlerts) ...<Widget>[
          _FirewallThreatAlertCard(
            alert: alert,
            isAdmin: isAdmin,
            canTriage: canTriage,
            onQuickBlock: () => _quickBlockFromAlert(alert),
            onApproveService: () => _approveServiceFromAlert(alert),
            onViewTraffic: () {
              final data = alert.data ?? const <String, dynamic>{};
              final tid = parseIntOrNull(data['targetId']);
              final ip = firewallAlertBlockableIp(data);
              final qs = <String>[
                if (tid != null) 'target=$tid',
                if (ip != null && ip.isNotEmpty)
                  'filterIp=${Uri.encodeQueryComponent(ip)}',
              ].join('&');
              context.go(
                qs.isEmpty ? '/firewall/traffic' : '/firewall/traffic?$qs',
              );
            },
            onReviewDrift: () {
              final tid = parseIntOrNull(alert.data?['targetId']);
              context.go(
                tid != null
                    ? '/firewall/rules?target=$tid&action=drift'
                    : '/firewall/rules?action=drift',
              );
            },
            onAck: () =>
                ref.read(alertsProvider.notifier).acknowledgeAlert(alert.id),
            onSilence: () =>
                showAlertSilenceSheet(context: context, ref: ref, alert: alert),
          ),
          const SizedBox(height: 10),
        ],
      ],
    );
  }

  Widget _buildServicesAndSuppressions(
    BuildContext context, {
    required int? selectedTargetId,
    required FirewallThreatsState threatsState,
    required List<FirewallThreatSuppression> visibleSuppressions,
    required bool isAdmin,
  }) {
    final known = selectedTargetId != null
        ? threatsState.knownServicesFor(selectedTargetId)
        : const <FirewallKnownService>[];
    final threatsError = threatsState.error;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (threatsError != null && threatsError.isNotEmpty) ...<Widget>[
          InlineErrorPanel(
            message: threatsError,
            onRetry: () {
              ref.read(firewallThreatsProvider.notifier).fetchSuppressions();
              if (selectedTargetId != null) {
                ref
                    .read(firewallThreatsProvider.notifier)
                    .fetchKnownServices(selectedTargetId);
              }
            },
          ),
          const SizedBox(height: 12),
        ],
        SectionCard(
          title: 'Serviços expostos conhecidos na WAN',
          subtitle: selectedTargetId == null
              ? 'Selecione um alvo específico no topo para ver os serviços conhecidos dele.'
              : 'Portas aprovadas não geram alertas de novo serviço exposto.',
          icon: Icons.lock_open_outlined,
          child: selectedTargetId == null
              ? const Text('Selecione um alvo no topo para listar.')
              : known.isEmpty
              ? const EmptyStateView(
                  icon: Icons.lock_outline,
                  title: 'Nenhum serviço conhecido cadastrado neste alvo',
                )
              : Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: known
                      .map(
                        (s) => SemanticChip(
                          label:
                              ':${s.port}/${s.proto.toUpperCase()}${s.notes != null && s.notes!.isNotEmpty ? ' · ${s.notes}' : ''}',
                          tone: s.approved
                              ? SemanticTone.success
                              : SemanticTone.secondary,
                        ),
                      )
                      .toList(growable: false),
                ),
        ),
        const SizedBox(height: 12),
        SectionCard(
          title: 'Supressões e exceções',
          subtitle: 'Regras anti-falso positivo por tipo de ameaça e IP/CIDR.',
          icon: Icons.notifications_off_outlined,
          child: visibleSuppressions.isEmpty
              ? const EmptyStateView(
                  icon: Icons.notifications_active_outlined,
                  title: 'Nenhuma supressão cadastrada',
                )
              : Column(
                  children: <Widget>[
                    for (final sup in visibleSuppressions) ...<Widget>[
                      NestedPanel(
                        child: Row(
                          children: <Widget>[
                            Expanded(
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: <Widget>[
                                  Text(
                                    '${sup.threatKind.isEmpty ? 'Todas as ameaças' : threatKindMeta(sup.threatKind).title}'
                                    '${sup.matchValue != null && sup.matchValue!.isNotEmpty ? ' · ${sup.matchValue}' : ''}',
                                    style: context.textTheme.titleSmall
                                        ?.copyWith(fontWeight: FontWeight.w700),
                                  ),
                                  Text(
                                    '${formatExpiryCountdown(sup.expiresAt)}'
                                    '${sup.reason != null && sup.reason!.isNotEmpty ? ' · ${sup.reason}' : ''}',
                                    style: context.textTheme.bodySmall,
                                  ),
                                ],
                              ),
                            ),
                            if (isAdmin)
                              IconButton(
                                tooltip: 'Remover supressão',
                                onPressed: () => ref
                                    .read(firewallThreatsProvider.notifier)
                                    .deleteSuppression(sup.id),
                                icon: Icon(
                                  Icons.delete_outline,
                                  color: context.semanticColors.error,
                                ),
                              ),
                          ],
                        ),
                      ),
                      const SizedBox(height: 8),
                    ],
                  ],
                ),
        ),
      ],
    );
  }
}

class _FirewallThreatAlertCard extends StatelessWidget {
  const _FirewallThreatAlertCard({
    required this.alert,
    required this.isAdmin,
    required this.canTriage,
    required this.onQuickBlock,
    required this.onApproveService,
    required this.onViewTraffic,
    required this.onReviewDrift,
    required this.onAck,
    required this.onSilence,
  });

  final AlertEvent alert;
  final bool isAdmin;
  final bool canTriage;
  final VoidCallback onQuickBlock;
  final VoidCallback onApproveService;
  final VoidCallback onViewTraffic;
  final VoidCallback onReviewDrift;
  final VoidCallback onAck;
  final VoidCallback onSilence;

  @override
  Widget build(BuildContext context) {
    final data = alert.data ?? const <String, dynamic>{};
    final threatKind = data['threatKind']?.toString() ?? 'unknown';
    final meta = threatKindMeta(threatKind);
    final sevTone = alertSeverityTone(alert.severity);
    final ip = firewallAlertBlockableIp(data);
    final country = data['country']?.toString();
    final asn = parseIntOrNull(data['asn']);
    final asnOrg = (data['asnOrg'] ?? data['asOrg'])?.toString();
    final targetName = data['targetName']?.toString();

    return SectionCard(
      title: '${meta.title}${targetName != null ? ' · $targetName' : ''}',
      subtitle: alert.message,
      icon: meta.icon,
      iconTone: sevTone,
      trailing: Wrap(
        spacing: 6,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: <Widget>[
          SemanticChip(
            label: alertSeverityLabel(alert.severity),
            tone: sevTone,
            compact: true,
          ),
          Text(
            formatRelativeTime(alert.createdAt),
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
        ],
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (ip != null || country != null) ...<Widget>[
            Wrap(
              spacing: 6,
              runSpacing: 6,
              children: <Widget>[
                if (ip != null)
                  SemanticChip(
                    label: ip,
                    tone: SemanticTone.primary,
                    compact: true,
                  ),
                if (country != null)
                  SemanticChip(
                    label: asn != null
                        ? '$country · AS$asn${asnOrg != null ? ' ($asnOrg)' : ''}'
                        : country,
                    tone: SemanticTone.info,
                    compact: true,
                  ),
              ],
            ),
            const SizedBox(height: 10),
          ],
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              if (ip != null &&
                  ip.isNotEmpty &&
                  threatKind != 'config_drift' &&
                  threatKind != 'new_exposed_service')
                Tooltip(
                  message: isAdmin
                      ? 'Bloqueio rápido O(1) com seleção de TTL'
                      : 'Requer perfil Administrador',
                  child: FilledButton.icon(
                    onPressed: isAdmin ? onQuickBlock : null,
                    style: FilledButton.styleFrom(
                      backgroundColor: context.semanticColors.error,
                      foregroundColor: context.semanticColors.onError,
                    ),
                    icon: const Icon(Icons.block, size: 17),
                    label: Text('Bloquear $ip'),
                  ),
                ),
              if (threatKind == 'new_exposed_service')
                Tooltip(
                  message: isAdmin
                      ? 'Marcar porta como serviço legítimo'
                      : 'Requer perfil Administrador',
                  child: FilledButton.icon(
                    onPressed: isAdmin ? onApproveService : null,
                    icon: const Icon(Icons.verified_outlined, size: 17),
                    label: const Text('Aprovar serviço'),
                  ),
                ),
              if (threatKind == 'config_drift')
                FilledButton.tonalIcon(
                  onPressed: onReviewDrift,
                  icon: const Icon(Icons.difference_outlined, size: 17),
                  label: const Text('Revisar drift'),
                ),
              OutlinedButton.icon(
                onPressed: onViewTraffic,
                icon: const Icon(Icons.hub_outlined, size: 17),
                label: const Text('Ver no mapa'),
              ),
              if (canTriage) ...<Widget>[
                OutlinedButton.icon(
                  onPressed: onSilence,
                  icon: const Icon(Icons.notifications_off_outlined, size: 17),
                  label: const Text('Silenciar'),
                ),
                TextButton(onPressed: onAck, child: const Text('Reconhecer')),
              ],
            ],
          ),
        ],
      ),
    );
  }
}
