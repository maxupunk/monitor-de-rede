import 'package:material_ui/material_ui.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alerts_page.dart';
import 'package:netmonitor_app/features/core/presentation/audit/audit_page.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_page.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/core_dashboard_widgets.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/dashboard_page.dart';
import 'package:netmonitor_app/features/core/presentation/device_tabs/device_core_tabs.dart';
import 'package:netmonitor_app/features/core/presentation/events/events_page.dart';
import 'package:netmonitor_app/features/core/presentation/logs/logs_page.dart';
import 'package:netmonitor_app/features/core/presentation/maintenance/maintenance_windows_page.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_detail_page.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitors_page.dart';
import 'package:netmonitor_app/features/core/presentation/onboarding/initial_setup_dialog.dart';
import 'package:netmonitor_app/features/core/presentation/scheduled_tasks/scheduled_tasks_page.dart';
import 'package:netmonitor_app/features/core/presentation/settings/core_settings_cards.dart';
import 'package:netmonitor_app/features/core/presentation/settings/settings_page.dart';
import 'package:netmonitor_app/features/core/presentation/users/users_page.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/features/core/providers/logs_provider.dart';
import 'package:netmonitor_app/features/core/providers/maintenance_windows_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/features/core/providers/scheduled_tasks_provider.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_alerts_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_history_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_layout_scaffold.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_objects_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_overview_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_rules_page.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_page.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_alert_actions.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_reputation_feeds_card.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_summary_widget.dart';

void _scheduleMonitorsRefresh(Ref ref, SseBus bus) => bus.scheduleRefresh(
  'core_monitors_resync',
  ref.read(monitorsProvider.notifier).refreshLoaded,
);

void _scheduleCoreResync(Ref ref, SseBus bus) {
  bus.scheduleRefresh(
    'core_alerts_resync',
    ref.read(alertsProvider.notifier).refreshLoaded,
  );
  _scheduleMonitorsRefresh(ref, bus);
  bus.scheduleRefresh(
    'maintenance_windows',
    ref.read(maintenanceWindowsProvider.notifier).refreshIfLoaded,
  );
  bus.scheduleRefresh(
    'firewall_targets',
    ref.read(firewallTargetsProvider.notifier).refreshIfLoaded,
  );
}

int _extractAlertId(Map<String, dynamic> data) =>
    parseIntOrNull(data['id'] ?? data['alertEventId']) ?? 0;

bool _isScheduledTaskNews(Map<String, dynamic> data) {
  final status = data['status']?.toString();
  return status == 'failed' || status == 'skipped';
}

final AiScreenContribution _firewallAiScreen = AiScreenContribution(
  id: 'firewall',
  title: 'Firewall',
  description:
      'Firewall multi-servidor (Debian nftables, OpenWrt fw4, MikroTik RouterOS), '
      'tráfego ao vivo, regras canônicas e ameaças.',
  contextBuilder: (ref, state) {
    final targets = ref.read(firewallTargetsProvider);
    final selected = targets.selectedTarget;
    final hasDraft =
        selected != null &&
        ref
            .read(firewallRulesetProvider)
            .forTarget(selected.id)
            .hasDraftChanges;
    return <String, dynamic>{
      'targetId': selected?.id,
      'targetName': selected?.name,
      'driverKind': selected?.driverKind.id,
      'status': selected?.status.id,
      'targetsCount': targets.targets.length,
      'openThreatsCount': targets.openThreatsTotal,
      'activeBlocksCount': targets.activeBlocksTotal,
      'hasDraftChanges': hasDraft,
      'tabPath': state.uri.path,
    };
  },
);

const Map<String, AiScreenContribution>
_coreAiScreens = <String, AiScreenContribution>{
  'dashboard': AiScreenContribution(
    id: 'dashboard',
    title: 'Dashboard',
    description:
        'Visão geral de saúde, monitores, alertas e eventos em tempo real.',
  ),
  'monitors': AiScreenContribution(
    id: 'monitors',
    title: 'Monitores',
    description: 'Monitores ICMP, TCP, HTTP/HTTPS, DNS, SNMP, SSH e TLS.',
  ),
  'monitor-detail': AiScreenContribution(
    id: 'monitor-detail',
    title: 'Detalhe do Monitor',
    description:
        'Latência, uptime, linha de base adaptativa e histórico do monitor.',
  ),
  'alerts': AiScreenContribution(
    id: 'alerts',
    title: 'Alertas',
    description: 'Incidentes ativos, análise de causa raiz e regras de alerta.',
  ),
  'events': AiScreenContribution(
    id: 'events',
    title: 'Eventos',
    description: 'Feed em tempo real SSE e histórico de eventos do sistema.',
  ),
  'logs': AiScreenContribution(
    id: 'logs',
    title: 'Logs Syslog',
    description: 'Logs recebidos via Syslog, padrões classificados e origens.',
  ),
  'maintenance-windows': AiScreenContribution(
    id: 'maintenance-windows',
    title: 'Janelas de Manutenção',
    description:
        'Janelas ativas, agendadas e encerradas para supressão de alertas.',
  ),
  'scheduled-tasks': AiScreenContribution(
    id: 'scheduled-tasks',
    title: 'Tarefas Agendadas',
    description: 'Rotinas automáticas periódicas e histórico de execuções.',
  ),
  'audit': AiScreenContribution(
    id: 'audit',
    title: 'Trilha de Auditoria',
    description: 'Registro de alterações, logins e execuções administrativas.',
  ),
};

/// Área Núcleo (ADR 017): nunca desliga.
///
/// Worker dono: Core (`lib/areas/core_area.dart` + `lib/features/core/`).
final AreaContribution coreArea = AreaContribution(
  id: ProductArea.core,
  routes: <RouteBase>[
    GoRoute(
      path: '/',
      name: 'dashboard',
      builder: (context, state) => const DashboardPage(),
    ),
    GoRoute(
      path: '/monitors',
      name: 'monitors',
      builder: (context, state) =>
          MonitorsPage(initialStatus: state.uri.queryParameters['status']),
    ),
    GoRoute(
      path: '/monitors/:id',
      name: 'monitor-detail',
      builder: (context, state) {
        final id = int.tryParse(state.pathParameters['id'] ?? '') ?? 0;
        return MonitorDetailPage(monitorId: id);
      },
    ),
    GoRoute(
      path: '/alerts',
      name: 'alerts',
      builder: (context, state) => AlertsPage(
        initialTab: state.uri.queryParameters['tab'],
        deviceId: int.tryParse(state.uri.queryParameters['deviceId'] ?? ''),
        ruleId: int.tryParse(state.uri.queryParameters['ruleId'] ?? ''),
        catalogKey: state.uri.queryParameters['catalog'],
      ),
    ),
    GoRoute(
      path: '/events',
      name: 'events',
      builder: (context, state) => const EventsPage(),
    ),
    GoRoute(
      path: '/logs',
      name: 'logs',
      builder: (context, state) => const LogsPage(),
    ),
    GoRoute(
      path: '/maintenance-windows',
      name: 'maintenance-windows',
      builder: (context, state) => const MaintenanceWindowsPage(),
    ),
    GoRoute(
      path: '/scheduled-tasks',
      name: 'scheduled-tasks',
      builder: (context, state) => const ScheduledTasksPage(),
    ),
    GoRoute(
      path: '/settings',
      name: 'settings',
      builder: (context, state) =>
          SettingsPage(initialTab: state.uri.queryParameters['tab']),
    ),
    GoRoute(
      path: '/users',
      name: 'users',
      builder: (context, state) => const UsersPage(),
    ),
    GoRoute(
      path: '/audit',
      name: 'audit',
      builder: (context, state) => const AuditPage(),
    ),
    GoRoute(
      path: '/backup',
      name: 'backup',
      builder: (context, state) =>
          BackupPage(initialTab: state.uri.queryParameters['tab']),
    ),
    GoRoute(path: '/storages', redirect: (_, _) => '/backup?tab=destinos'),
    GoRoute(path: '/databases', redirect: (_, _) => '/backup?tab=databases'),
    GoRoute(
      path: '/firewall',
      name: 'firewall-overview',
      builder: (context, state) => FirewallLayoutScaffold(
        activeTab: FirewallTab.overview,
        targetQueryParam: state.uri.queryParameters['target'],
        deviceIdQueryParam: state.uri.queryParameters['deviceId'],
        child: const FirewallOverviewPage(),
      ),
    ),
    GoRoute(
      path: '/firewall/traffic',
      name: 'firewall-traffic',
      builder: (context, state) => FirewallLayoutScaffold(
        activeTab: FirewallTab.traffic,
        targetQueryParam: state.uri.queryParameters['target'],
        deviceIdQueryParam: state.uri.queryParameters['deviceId'],
        child: FirewallTrafficPage(
          initialFilterIp: state.uri.queryParameters['filterIp'],
        ),
      ),
    ),
    GoRoute(
      path: '/firewall/rules',
      name: 'firewall-rules',
      builder: (context, state) => FirewallLayoutScaffold(
        activeTab: FirewallTab.rules,
        targetQueryParam: state.uri.queryParameters['target'],
        deviceIdQueryParam: state.uri.queryParameters['deviceId'],
        child: FirewallRulesPage(
          initialMode: state.uri.queryParameters['mode'],
          initialWizard: state.uri.queryParameters['wizard'],
          initialPort: state.uri.queryParameters['port'],
          initialProto: state.uri.queryParameters['proto'],
          initialAction: state.uri.queryParameters['action'],
        ),
      ),
    ),
    GoRoute(
      path: '/firewall/objects',
      name: 'firewall-objects',
      builder: (context, state) => FirewallLayoutScaffold(
        activeTab: FirewallTab.objects,
        targetQueryParam: state.uri.queryParameters['target'],
        deviceIdQueryParam: state.uri.queryParameters['deviceId'],
        child: const FirewallObjectsPage(),
      ),
    ),
    GoRoute(
      path: '/firewall/alerts',
      name: 'firewall-alerts',
      builder: (context, state) => FirewallLayoutScaffold(
        activeTab: FirewallTab.alerts,
        targetQueryParam: state.uri.queryParameters['target'],
        deviceIdQueryParam: state.uri.queryParameters['deviceId'],
        child: const FirewallAlertsPage(),
      ),
    ),
    GoRoute(
      path: '/firewall/history',
      name: 'firewall-history',
      builder: (context, state) => FirewallLayoutScaffold(
        activeTab: FirewallTab.history,
        targetQueryParam: state.uri.queryParameters['target'],
        deviceIdQueryParam: state.uri.queryParameters['deviceId'],
        child: const FirewallHistoryPage(),
      ),
    ),
  ],
  routeMeta: <String, AreaRouteMeta>{
    '/': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['dashboard'],
    ),
    '/monitors': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['monitors'],
    ),
    '/monitors/:id': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['monitor-detail'],
    ),
    '/alerts': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['alerts'],
    ),
    '/events': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['events'],
    ),
    '/logs': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['logs'],
    ),
    '/maintenance-windows': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['maintenance-windows'],
    ),
    '/scheduled-tasks': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _coreAiScreens['scheduled-tasks'],
    ),
    '/settings': const AreaRouteMeta(area: ProductArea.core),
    '/users': const AreaRouteMeta(area: ProductArea.core, requiresAdmin: true),
    '/audit': AreaRouteMeta(
      area: ProductArea.core,
      requiresAdmin: true,
      aiScreen: _coreAiScreens['audit'],
    ),
    '/backup': const AreaRouteMeta(area: ProductArea.core, requiresAdmin: true),
    '/firewall': AreaRouteMeta(
      area: ProductArea.core,
      aiScreen: _firewallAiScreen,
    ),
  },
  nav: const <NavEntry>[
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 10,
      item: NavItemSpec(
        title: 'Dashboard',
        icon: Icons.dashboard_outlined,
        to: '/',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 30,
      item: NavItemSpec(
        title: 'Dispositivos',
        icon: Icons.devices_outlined,
        to: '/devices',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 35,
      item: NavItemSpec(
        title: 'Firewall',
        icon: Icons.shield_outlined,
        to: '/firewall',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 40,
      item: NavItemSpec(
        title: 'Monitores',
        icon: Icons.monitor_heart_outlined,
        to: '/monitors',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 50,
      item: NavItemSpec(
        title: 'Alertas',
        icon: Icons.notifications_outlined,
        to: '/alerts',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 60,
      item: NavItemSpec(title: 'Eventos', icon: Icons.history, to: '/events'),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.monitoring,
      order: 70,
      item: NavItemSpec(
        title: 'Logs',
        icon: Icons.article_outlined,
        to: '/logs',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.operations,
      order: 10,
      item: NavItemSpec(
        title: 'Manutenção',
        icon: Icons.build_circle_outlined,
        to: '/maintenance-windows',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.operations,
      order: 20,
      item: NavItemSpec(
        title: 'Tarefas agendadas',
        icon: Icons.event_repeat_outlined,
        to: '/scheduled-tasks',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.admin,
      order: 10,
      item: NavItemSpec(
        title: 'Usuários e acessos',
        icon: Icons.people_outline,
        to: '/users',
        admin: true,
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.admin,
      order: 20,
      item: NavItemSpec(
        title: 'Trilha de auditoria',
        icon: Icons.verified_user_outlined,
        to: '/audit',
        admin: true,
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.admin,
      order: 40,
      item: NavItemSpec(
        title: 'Backup',
        icon: Icons.settings_backup_restore,
        to: '/backup',
        admin: true,
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.admin,
      order: 50,
      item: NavItemSpec(
        title: 'Configurações',
        icon: Icons.settings_outlined,
        to: '/settings',
      ),
    ),
    NavEntry(
      area: ProductArea.core,
      section: NavSectionId.admin,
      order: 60,
      item: NavItemSpec(
        title: 'Instalar aplicativo',
        icon: Icons.install_mobile_outlined,
        action: NavAction.installPwa,
        pwa: true,
      ),
    ),
  ],
  widgets: <String, DashboardWidgetContribution>{
    ...buildCoreDashboardWidgets(),
    'firewall_summary': DashboardWidgetContribution(
      type: 'firewall_summary',
      builder: (_, config) => FirewallSummaryCard(config: config),
    ),
  },
  aiScreens: <String, AiScreenContribution>{
    ..._coreAiScreens,
    'firewall': _firewallAiScreen,
  },
  serverConnectPaths: const <ServerConnectPathContribution>[
    ServerConnectPathContribution(
      id: 'lan',
      order: 10,
      title: 'Na mesma rede',
      description:
          'O servidor está na rede local desta central. Conexão direta, sem VPN e sem passar pela internet.',
      icon: Icons.lan_outlined,
      addressKinds: <String>['lan'],
    ),
    ServerConnectPathContribution(
      id: 'internet',
      order: 30,
      title: 'Pela internet (HTTPS)',
      description:
          'Sem VPN: o servidor disca para o domínio desta central. Use só com HTTPS — é ele que cifra o canal.',
      icon: Icons.public,
      addressKinds: <String>['domain', 'public', 'custom'],
    ),
  ],
  settingsTabs: const <SettingsTabContribution>[
    SettingsTabContribution(
      value: 'geral',
      title: 'Geral',
      icon: Icons.tune,
      order: 10,
    ),
    SettingsTabContribution(
      value: 'conectividade',
      title: 'Conectividade',
      icon: Icons.settings_ethernet,
      order: 20,
    ),
    SettingsTabContribution(
      value: 'notificacoes',
      title: 'Notificações',
      icon: Icons.notifications_outlined,
      order: 40,
    ),
    SettingsTabContribution(
      value: 'ia',
      title: 'Inteligência artificial',
      icon: Icons.smart_toy_outlined,
      order: 50,
    ),
    SettingsTabContribution(
      value: 'sistema',
      title: 'Sistema',
      icon: Icons.storage_outlined,
      order: 60,
    ),
  ],
  settingsCards: <SettingsCardContribution>[
    ...buildCoreSettingsCards(),
    SettingsCardContribution(
      tab: 'conectividade',
      order: 30,
      area: ProductArea.core,
      builder: (_) => const FirewallReputationFeedsCard(),
    ),
  ],
  deviceDetailTabs: <DeviceDetailTabContribution>[
    ...buildCoreDeviceDetailTabs(),
    DeviceDetailTabContribution(
      id: 'firewall',
      title: 'Firewall',
      icon: Icons.shield_outlined,
      order: 45,
      area: ProductArea.core,
      builder: (_, deviceId) => DeviceFirewallTab(deviceId: deviceId),
    ),
  ],
  alertActions: buildFirewallAlertActions(),
  shellOverlays: <WidgetBuilder>[(_) => const OnboardingShellOverlay()],
  sseBuilder: (ref) => <String, SseRoute>{
    // O que mudou com o stream fora do ar não é reenviado: ao voltar (ou ao
    // perder eventos), o que já estava em alguma tela é lido de novo, uma vez.
    for (final type in const <String>['stream:connected', 'stream:resync'])
      type: SseRoute(
        ephemeral: true,
        handle: (_, _, bus) => _scheduleCoreResync(ref, bus),
      ),
    'device:status': SseRoute(
      handle: (data, _, _) =>
          ref.read(monitorsProvider.notifier).applyDeviceStatus(data),
    ),
    'areas:updated': SseRoute(
      handle: (data, _, _) => ref.read(areasProvider.notifier).apply(data),
    ),
    'user:access_updated': SseRoute(
      handle: (data, _, _) => ref.read(authProvider.notifier).applyAccess(data),
    ),
    'user:menu_updated': SseRoute(
      handle: (data, _, _) =>
          ref.read(authProvider.notifier).applyMenuPrefs(data),
    ),
    'monitor:result': SseRoute(
      handle: (data, _, _) {
        final notifier = ref.read(monitorsProvider.notifier);
        if (notifier.applyRealtimeResult(data)) {
          notifier.applyRealtimeMetrics(data);
        }
      },
    ),
    'metric:recorded': SseRoute(
      handle: (data, _, _) =>
          ref.read(monitorsProvider.notifier).applyRealtimeMetrics(data),
    ),
    'interface:traffic': SseRoute(
      ephemeral: true,
      handle: (data, _, _) =>
          ref.read(monitorsProvider.notifier).applyInterfaceTraffic(data),
    ),
    'alert:triggered': SseRoute(
      handle: (data, event, bus) {
        final notifier = ref.read(alertsProvider.notifier);
        bus.scheduleRefresh('alerts', notifier.fetchActiveAlerts);
        bus.scheduleRefresh('alerts_rca', notifier.refreshRootCauseIfLoaded);
        notifier.applyRealtimeAlert(data, receivedAt: event.timestamp);
      },
    ),
    'alert:decider_triage': SseRoute(
      handle: (data, _, _) {
        final triage = data['deciderTriage'];
        if (triage is Map) {
          ref
              .read(alertsProvider.notifier)
              .applyDeciderTriage(
                _extractAlertId(data),
                Map<String, dynamic>.from(triage),
              );
        }
      },
    ),
    'alert:ai_summary': SseRoute(
      handle: (data, _, _) {
        final summary = data['aiSummary'];
        if (summary is Map) {
          ref
              .read(alertsProvider.notifier)
              .applyAiSummary(
                _extractAlertId(data),
                Map<String, dynamic>.from(summary),
              );
        }
      },
    ),
    'alert:updated': SseRoute(
      handle: (data, event, _) => ref
          .read(alertsProvider.notifier)
          .applyRealtimeAlert(data, receivedAt: event.timestamp),
    ),
    'alert:resolved': SseRoute(
      handle: (data, _, bus) {
        final notifier = ref.read(alertsProvider.notifier);
        bus.scheduleRefresh('alerts_rca', notifier.refreshRootCauseIfLoaded);
        notifier.patchAlertEvent(
          _extractAlertId(data),
          status: 'resolved',
          resolvedAt: data['resolvedAt'] as String?,
        );
      },
    ),
    'alert:acknowledged': SseRoute(
      handle: (data, _, _) => ref
          .read(alertsProvider.notifier)
          .patchAlertEvent(
            _extractAlertId(data),
            status: 'acknowledged',
            silencedUntil: data['silencedUntil'] as String?,
          ),
    ),
    'alert:silenced': SseRoute(
      handle: (data, _, _) => ref
          .read(alertsProvider.notifier)
          .patchAlertEvent(
            _extractAlertId(data),
            status: 'silenced',
            silencedUntil: data['silencedUntil'] as String?,
          ),
    ),
    for (final type in const <String>[
      'alert_rule:created',
      'alert_rule:updated',
    ])
      type: SseRoute(
        handle: (data, _, bus) {
          final notifier = ref.read(alertsProvider.notifier);
          if (notifier.applyRealtimeRule(data)) {
            bus.scheduleRefresh('alert_rules', notifier.refreshRulesIfLoaded);
          }
        },
      ),
    'alert_rule:deleted': SseRoute(
      handle: (data, _, _) {
        final id = (data['id'] as num?)?.toInt();
        if (id != null) ref.read(alertsProvider.notifier).removeAlertRule(id);
      },
    ),
    'logs:template_classified': SseRoute(
      handle: (data, _, _) =>
          ref.read(logsProvider.notifier).applyTemplateClassified(data),
    ),
    'maintenance_windows:updated': SseRoute(
      handle: (_, _, bus) {
        final notifier = ref.read(maintenanceWindowsProvider.notifier);
        bus.scheduleRefresh('maintenance_windows', notifier.refreshIfLoaded);
        // O selo "Em manutenção" do monitor vem da janela.
        _scheduleMonitorsRefresh(ref, bus);
      },
    ),
    'backup_plan:updated': SseRoute(
      ephemeral: true,
      handle: (_, _, bus) {
        final notifier = ref.read(backupProvider.notifier);
        bus.scheduleRefresh('backup_plan', notifier.refreshPlanIfLoaded);
      },
    ),
    'backup_plan:run': SseRoute(
      ephemeral: true,
      handle: (data, _, _) => ref.read(backupProvider.notifier).applyRun(data),
    ),
    // Recado entre os processos da central, não é notícia: o que a tela mostra
    // vem no `backup_plan:run`.
    'backup_plan:cancel': SseRoute(ephemeral: true, handle: (_, _, _) {}),
    'backup:failed': SseRoute(
      handle: (_, _, bus) {
        final notifier = ref.read(backupProvider.notifier);
        bus.scheduleRefresh('backup_plan', notifier.refreshPlanIfLoaded);
      },
    ),
    'scheduled_task:updated': SseRoute(
      isEphemeral: (data) => !_isScheduledTaskNews(data),
      handle: (data, _, _) =>
          ref.read(scheduledTasksProvider.notifier).applyUpdated(data),
    ),
    'firewall:snapshot': SseRoute(
      ephemeral: true,
      handle: (data, _, _) =>
          ref.read(firewallTargetsProvider.notifier).applySnapshot(data),
    ),
    'firewall:target_updated': SseRoute(
      handle: (data, _, _) =>
          ref.read(firewallTargetsProvider.notifier).applyTargetUpdated(data),
    ),
    'firewall:apply_progress': SseRoute(
      ephemeral: true,
      handle: (data, _, _) {
        ref.read(firewallTargetsProvider.notifier).applyProgress(data);
        ref.read(firewallRulesetProvider.notifier).onApplyProgressEvent(data);
      },
    ),
    'firewall:traffic_snapshot': SseRoute(
      ephemeral: true,
      handle: (data, _, _) =>
          ref.read(firewallTrafficProvider.notifier).applyTrafficSnapshot(data),
    ),
    'firewall:traffic_frame': SseRoute(
      ephemeral: true,
      handle: (data, _, _) =>
          ref.read(firewallTrafficProvider.notifier).applyTrafficFrame(data),
    ),
    'firewall:threat_detected': SseRoute(
      ephemeral: true,
      handle: (data, _, _) =>
          ref.read(firewallTrafficProvider.notifier).applyThreatDetected(data),
    ),
  },
);
