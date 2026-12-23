import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/models/link_test_models.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/features/network/providers/link_tests_provider.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';
import 'package:netmonitor_app/features/network/widgets/device_access_host.dart';
import 'package:netmonitor_app/features/network/widgets/device_delete_dialog.dart';
import 'package:netmonitor_app/features/network/widgets/device_detail/device_detail_actions_bar.dart';
import 'package:netmonitor_app/features/network/widgets/device_detail/device_detail_tabs.dart';
import 'package:netmonitor_app/features/network/widgets/device_form_sheet.dart';
import 'package:netmonitor_app/features/network/widgets/diagnostics_dialogs.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/features/network/widgets/device_detail/device_detail_tabs.dart';

class DeviceDetailPage extends ConsumerStatefulWidget {
  const DeviceDetailPage({
    super.key,
    required this.deviceId,
    this.initialTab,
    this.initialSection,
  });

  final int deviceId;
  final String? initialTab;
  final String? initialSection;

  @override
  ConsumerState<DeviceDetailPage> createState() => _DeviceDetailPageState();
}

class _DeviceDetailPageState extends ConsumerState<DeviceDetailPage> {
  String _selectedTabId = 'overview';

  @override
  void initState() {
    super.initState();
    if (widget.initialTab != null && widget.initialTab!.isNotEmpty) {
      _selectedTabId = widget.initialTab!;
    }
    Future<void>.microtask(() {
      ref
          .read(deviceDetailProvider.notifier)
          .loadDeviceDetails(widget.deviceId);
      // O dispositivo só traz o id da rede; o nome vem da lista de redes.
      if (ref.read(authProvider).canRead(ProductArea.network) &&
          ref.read(networksProvider).items.isEmpty) {
        ref.read(networksProvider.notifier).fetchNetworks();
      }
    });
  }

  @override
  void didUpdateWidget(covariant DeviceDetailPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.deviceId != widget.deviceId) {
      Future<void>.microtask(
        () => ref
            .read(deviceDetailProvider.notifier)
            .loadDeviceDetails(widget.deviceId),
      );
    }
    if (widget.initialTab != null &&
        widget.initialTab != oldWidget.initialTab) {
      _selectedTabId = widget.initialTab!;
    }
  }

  Future<void> _confirmDelete(DeviceModel device) async {
    final deleted = await confirmAndDeleteDevice(context, ref, device);
    if (deleted && mounted) context.go('/devices');
  }

  Future<void> _pollSnmp(int deviceId) async {
    final ok = await ref
        .read(deviceDetailProvider.notifier)
        .triggerSnmpPoll(deviceId);
    if (!mounted || widget.deviceId != deviceId) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          ok
              ? 'Coleta SNMP concluída.'
              : ref.read(deviceDetailProvider).error ??
                    'Não foi possível coletar por SNMP.',
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    listenStreamReconnect(
      ref,
      () => ref
          .read(deviceDetailProvider.notifier)
          .loadDeviceDetails(widget.deviceId),
    );
    final detail = ref.watch(deviceDetailProvider);
    final auth = ref.watch(authProvider);
    // As portas e as credenciais são rotas da área Rede: sem ela, o servidor
    // recusa a leitura.
    final canReadNetwork = auth.canRead(ProductArea.network);
    final canWriteNetwork = auth.canWriteIn(ProductArea.network);
    final visibleAreas = ref.watch(visibleAreasProvider);
    final networkEnabled = visibleAreas.contains(ProductArea.network);
    // A store é uma só: enquanto o novo carrega, o anterior não aparece.
    final device = detail.device?.id == widget.deviceId ? detail.device : null;
    final caps = detail.capabilities;

    if (device == null &&
        (detail.loading || detail.device != null || detail.error == null)) {
      return const LoadingStateView(
        message: 'Carregando detalhes do equipamento...',
      );
    }
    if (device == null) {
      return ErrorStateView(
        message: detail.error ?? 'Equipamento não encontrado.',
        onRetry: () => ref
            .read(deviceDetailProvider.notifier)
            .loadDeviceDetails(widget.deviceId),
      );
    }

    // Composição declarativa: abas nativas + aba Wi-Fi (plugin teal) + abas de Core/VPN/Plugins via DeviceDetailTabRegistry.
    final registryTabs = DeviceDetailTabRegistry.resolve(
      deviceId: widget.deviceId,
      visibleAreas: visibleAreas,
    );

    final tabs = <_ResolvedTab>[
      _ResolvedTab(
        id: 'overview',
        title: 'Visão Geral',
        icon: Icons.dashboard_outlined,
        isPlugin: false,
        builder: (_) => DeviceOverviewTab(detail: detail),
      ),
      if (canReadNetwork)
        _ResolvedTab(
          id: 'interfaces',
          title: 'Interfaces (${detail.interfaces.length})',
          icon: Icons.settings_ethernet,
          isPlugin: false,
          builder: (_) => DeviceInterfacesTab(
            device: device,
            detail: detail,
            canWrite: canWriteNetwork,
          ),
        ),
      if (canReadNetwork)
        _ResolvedTab(
          id: 'credentials',
          title: 'Credenciais',
          icon: Icons.vpn_key_outlined,
          isPlugin: false,
          builder: (_) => SectionCard(
            title: 'Credenciais e Acesso Dedicado',
            subtitle:
                'Transporte SSH/HTTP/Telnet e chave dedicada (ADR 012/016)',
            icon: Icons.lock_outline,
            child: DeviceAccessPanel(deviceId: device.id),
          ),
        ),
      _ResolvedTab(
        id: 'events',
        title: 'Eventos (${detail.events.length})',
        icon: Icons.event_note_outlined,
        isPlugin: false,
        builder: (_) => DeviceEventsTab(
          events: detail.events,
          failed: detail.failedSections.contains(DeviceDetailSection.events),
        ),
      ),
      if (networkEnabled &&
          (caps?.wifi == true ||
              ref.watch(wifiClientsProvider).snapshotFor(device.id) != null))
        _ResolvedTab(
          id: 'wifi',
          title: 'Clientes Wi-Fi',
          icon: Icons.wifi,
          isPlugin: true,
          builder: (_) => DeviceWifiTab(device: device),
        ),
      for (final ext in registryTabs)
        _ResolvedTab(
          id: ext.id,
          title: ext.title,
          icon: ext.icon,
          isPlugin:
              ext.tone == SemanticTone.plugin ||
              ext.id == 'plugins' ||
              ext.id.startsWith('plugin-'),
          builder: (ctx) => ext.builder(ctx, device.id),
        ),
    ];

    final activeIndex = tabs
        .indexWhere((t) => t.id == _selectedTabId)
        .clamp(0, tabs.length - 1);
    final activeTab = tabs[activeIndex];
    final tabKeySignature = tabs.map((t) => t.id).join('|');

    // Telemetria rápida extraída das métricas recentes
    double? latestCpu;
    double? latestMem;
    for (final m in detail.metrics.reversed) {
      if (latestCpu == null &&
          (m.metricName == 'cpu_usage' || m.metricName == 'cpuUsagePercent')) {
        latestCpu = m.metricValue;
      }
      if (latestMem == null &&
          (m.metricName == 'memory_usage' ||
              m.metricName == 'memoryUsagePercent')) {
        latestMem = m.metricValue;
      }
      if (latestCpu != null && latestMem != null) break;
    }
    final upIfaces = detail.interfaces
        .where((i) => i.operStatus?.toLowerCase() == 'up')
        .length;
    final upMonitors = detail.monitors
        .where((m) => m.status == 'up' || m.status == 'online')
        .length;

    Future<void> editDevice() async {
      final saved = await showDeviceFormSheet(
        context: context,
        existing: device,
      );
      if (saved != null && mounted) {
        ref.read(deviceDetailProvider.notifier).loadDeviceDetails(device.id);
      }
    }

    void openLinkTest() {
      ref.read(pendingLinkTestDraftProvider.notifier).state =
          LinkTestRequestDraft(kind: 'server', targetDeviceId: device.id);
      context.go('/link-tests?deviceId=${device.id}');
    }

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;
        return RefreshIndicator(
          onRefresh: () => ref
              .read(deviceDetailProvider.notifier)
              .loadDeviceDetails(widget.deviceId),
          child: CustomScrollView(
            slivers: <Widget>[
              SliverToBoxAdapter(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    SectionCard(
                      padding: EdgeInsets.all(isCompact ? 12 : 16),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: <Widget>[
                          Row(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: <Widget>[
                              IconButton(
                                visualDensity: VisualDensity.compact,
                                tooltip: 'Voltar para Dispositivos',
                                onPressed: () => context.go('/devices'),
                                icon: const Icon(Icons.arrow_back),
                              ),
                              const SizedBox(width: 4),
                              Container(
                                width: isCompact ? 40 : 48,
                                height: isCompact ? 40 : 48,
                                decoration: BoxDecoration(
                                  color: context.colorScheme.primaryContainer,
                                  borderRadius: BorderRadius.circular(12),
                                ),
                                child: Icon(
                                  deviceTypeIcon(device.type),
                                  size: isCompact ? 22 : 26,
                                  color: context.colorScheme.onPrimaryContainer,
                                ),
                              ),
                              const SizedBox(width: 10),
                              Expanded(
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: <Widget>[
                                    Wrap(
                                      spacing: 8,
                                      runSpacing: 4,
                                      crossAxisAlignment:
                                          WrapCrossAlignment.center,
                                      children: <Widget>[
                                        Text(
                                          device.name,
                                          style:
                                              (isCompact
                                                      ? context
                                                            .textTheme
                                                            .titleMedium
                                                      : context
                                                            .textTheme
                                                            .headlineSmall)
                                                  ?.copyWith(
                                                    fontWeight: FontWeight.w800,
                                                  ),
                                        ),
                                        StatusIndicator.fromStatus(
                                          device.status,
                                          compact: isCompact,
                                        ),
                                      ],
                                    ),
                                    const SizedBox(height: 4),
                                    Wrap(
                                      spacing: 6,
                                      runSpacing: 4,
                                      children: <Widget>[
                                        if (device.hasIp)
                                          SemanticChip(
                                            label: device.ipAddress!,
                                            tone: SemanticTone.primary,
                                            compact: true,
                                            icon: Icons.lan_outlined,
                                          ),
                                        if (device.macAddress != null &&
                                            !isCompact)
                                          SemanticChip(
                                            label: device.macAddress!,
                                            tone: SemanticTone.secondary,
                                            compact: true,
                                          ),
                                        if (device.site != null)
                                          SemanticChip(
                                            label: device.site!.name,
                                            tone: SemanticTone.info,
                                            compact: true,
                                            icon: Icons.domain_outlined,
                                          ),
                                        if (!isCompact &&
                                            (device.vendor != null ||
                                                device.model != null))
                                          SemanticChip(
                                            label: [
                                              if (device.vendor != null)
                                                device.vendor!,
                                              if (device.model != null)
                                                device.model!,
                                            ].join(' '),
                                            tone: SemanticTone.info,
                                            compact: true,
                                          ),
                                      ],
                                    ),
                                  ],
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 12),
                          const Divider(height: 1),
                          const SizedBox(height: 10),
                          DeviceDetailActionsBar(
                            device: device,
                            canWrite: auth.canWriteIn(ProductArea.core),
                            canWriteNetwork: canWriteNetwork,
                            networkEnabled: networkEnabled,
                            pollingSnmp: detail.pollingSnmp,
                            isCompact: isCompact,
                            onQuickPing: () => showQuickPingDialog(
                              context,
                              deviceId: device.id,
                              deviceName: device.name,
                            ),
                            onTraceroute: () => showTracerouteDialog(
                              context,
                              initialHost: device.ipAddress,
                            ),
                            onPlaybook: () => showDiagnosticPlaybookDialog(
                              context,
                              device: device,
                            ),
                            onPortScan: () => showPortScanDialog(
                              context,
                              initialHost: device.ipAddress,
                            ),
                            onLinkTest: openLinkTest,
                            onSnmpPoll: () => _pollSnmp(device.id),
                            onSnmpScan: () => showSnmpScanDialog(
                              context,
                              deviceId: device.id,
                              deviceName: device.name,
                            ),
                            onEdit: editDevice,
                            onDelete: () => _confirmDelete(device),
                          ),
                        ],
                      ),
                    ),
                    if (detail.loadError != null ||
                        detail.failedSections.isNotEmpty) ...<Widget>[
                      const SizedBox(height: 10),
                      InlineErrorPanel(
                        message: detail.loadError != null
                            ? 'Não foi possível atualizar este dispositivo; os dados abaixo podem estar desatualizados. ${detail.loadError}'
                            : 'Não foi possível carregar ${detail.failedSections.map((s) => s.label).join(', ')}.',
                        onRetry: () => ref
                            .read(deviceDetailProvider.notifier)
                            .loadDeviceDetails(widget.deviceId),
                      ),
                    ],
                    const SizedBox(height: 10),
                    ResponsiveGrid(
                      xs: 2,
                      sm: 2,
                      md: 4,
                      lg: 4,
                      xl: 4,
                      spacing: isCompact ? 8 : 12,
                      runSpacing: isCompact ? 8 : 12,
                      children: <Widget>[
                        KpiCard(
                          label: 'CPU',
                          value: latestCpu != null
                              ? formatPercent(latestCpu)
                              : '—',
                          icon: Icons.memory,
                          tone: latestCpu != null && latestCpu > 85
                              ? SemanticTone.error
                              : SemanticTone.primary,
                        ),
                        KpiCard(
                          label: 'Memória',
                          value: latestMem != null
                              ? formatPercent(latestMem)
                              : '—',
                          icon: Icons.sd_storage_outlined,
                          tone: latestMem != null && latestMem > 85
                              ? SemanticTone.warning
                              : SemanticTone.info,
                        ),
                        if (canReadNetwork)
                          KpiCard(
                            label: 'Interfaces',
                            value: '$upIfaces / ${detail.interfaces.length}',
                            subtitle: 'Ativas',
                            icon: Icons.settings_ethernet,
                            tone: SemanticTone.success,
                          ),
                        KpiCard(
                          label: 'Monitores',
                          value: '$upMonitors / ${detail.monitors.length}',
                          subtitle: 'Saudáveis',
                          icon: Icons.monitor_heart_outlined,
                          tone: upMonitors == detail.monitors.length
                              ? SemanticTone.success
                              : SemanticTone.warning,
                        ),
                      ],
                    ),
                    const SizedBox(height: 10),
                  ],
                ),
              ),
              AppTabBar.pinned(
                key: ValueKey<String>(tabKeySignature),
                tabs: <AppTabItem>[
                  for (final tab in tabs)
                    AppTabItem(
                      label: tab.title,
                      icon: tab.icon,
                      tone: tab.isPlugin ? SemanticTone.plugin : null,
                    ),
                ],
                selectedIndex: activeIndex,
                onSelected: (index) {
                  setState(() => _selectedTabId = tabs[index].id);
                },
              ),
              SliverPadding(
                padding: const EdgeInsets.only(top: 12, bottom: 24),
                sliver: SliverToBoxAdapter(child: activeTab.builder(context)),
              ),
            ],
          ),
        );
      },
    );
  }
}

class _ResolvedTab {
  const _ResolvedTab({
    required this.id,
    required this.title,
    required this.icon,
    required this.isPlugin,
    required this.builder,
  });

  final String id;
  final String title;
  final IconData icon;
  final bool isPlugin;
  final WidgetBuilder builder;
}
