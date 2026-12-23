import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_empty_state.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_fleet_tab.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_logic.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_read_problems_panel.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_signal_map_view.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_logic.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_sheets.dart';
import 'package:netmonitor_app/features/network/widgets/wifi_qr_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_logic.dart';
export 'package:netmonitor_app/features/network/widgets/wifi/wifi_signal_map_view.dart';
export 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_sheets.dart';

class WifiClientsPage extends ConsumerStatefulWidget {
  const WifiClientsPage({super.key, this.initialTab});

  final String? initialTab;

  @override
  ConsumerState<WifiClientsPage> createState() => _WifiClientsPageState();
}

class _WifiClientsPageState extends ConsumerState<WifiClientsPage>
    with SingleTickerProviderStateMixin {
  late final TabController _tabController;
  final TextEditingController _searchCtrl = TextEditingController();
  int? _apFilter;
  String _ssidFilter = 'all';
  String _bandFilter = 'all';
  String _gradeFilter = 'all';
  bool _watchedOnly = false;
  int _tabIndex = 0;
  VoidCallback? _releaseWifiInterest;

  bool get _isMapTab => _tabIndex == 1;

  @override
  void initState() {
    super.initState();
    _tabController = TabController(
      length: 3,
      vsync: this,
      initialIndex: resolveWifiInitialTabIndex(widget.initialTab),
    );
    _tabIndex = _tabController.index;
    _tabController.addListener(_syncWifiInterest);
    // Adquire interesse SSE `'wifi'` (ZERO polling — AGENTS.md §9) e hidrata
    // sob demanda os provedores Wi-Fi registrados no contrato ADR 017.
    Future<void>.microtask(() {
      _syncWifiInterest();
      _hydrateSources();
    });
  }

  @override
  void didUpdateWidget(covariant WifiClientsPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initialTab != widget.initialTab) {
      final target = resolveWifiInitialTabIndex(widget.initialTab);
      if (_tabController.index != target) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && _tabController.index != target) {
            _tabController.animateTo(target);
          }
        });
      }
    }
  }

  Future<void> _hydrateSources({bool force = false}) async {
    if (!mounted) return;
    final providers = ref.read(wifiSourceProvidersProvider);
    for (final provider in providers) {
      if (!mounted) return;
      await provider.ensureLoaded(ref, force: force);
    }
  }

  void _syncWifiInterest() {
    if (!mounted) return;
    final nextIndex = _tabController.index;
    final onMapTab = nextIndex == 1;
    if (onMapTab && _releaseWifiInterest == null) {
      _releaseWifiInterest = ref
          .read(sseServiceProvider.notifier)
          .acquireInterest('wifi');
    } else if (!onMapTab && _releaseWifiInterest != null) {
      _releaseWifiInterest?.call();
      _releaseWifiInterest = null;
    }
    if (_tabIndex != nextIndex) {
      setState(() => _tabIndex = nextIndex);
    }
  }

  @override
  void dispose() {
    _releaseWifiInterest?.call();
    _releaseWifiInterest = null;
    _tabController.removeListener(_syncWifiInterest);
    _tabController.dispose();
    _searchCtrl.dispose();
    super.dispose();
  }

  void _openStationInspector(WifiStationRow row) {
    showWifiStationInspectorSheet(context, ref: ref, row: row);
  }

  void _goToFleetTab() {
    if (_tabController.index != 2) {
      _tabController.animateTo(2);
    }
  }

  void _clearFilters() {
    setState(() {
      _searchCtrl.clear();
      _apFilter = null;
      _ssidFilter = 'all';
      _bandFilter = 'all';
      _gradeFilter = 'all';
      _watchedOnly = false;
    });
  }

  void _handleFleetChanged() {
    if (!mounted) return;
    if (ref.read(authProvider).canWrite) {
      ref.read(wifiClientsProvider.notifier).refresh();
    }
  }

  @override
  Widget build(BuildContext context) {
    final wifi = ref.watch(wifiClientsProvider);
    final auth = ref.watch(authProvider);
    final canWrite = auth.canWrite;
    final canManagePlugins = auth.canManagePlugins;
    final sourceProviders = ref.watch(wifiSourceProvidersProvider);
    final sources = WifiHubSourcesSummary.watchAll(ref, sourceProviders);
    final allRows = wifi.rows;
    final watchedByMac = wifi.watchedByMac;
    final router = GoRouter.maybeOf(context);

    final ssids =
        allRows
            .map((r) => r.station.ssid)
            .whereType<String>()
            .where((s) => s.isNotEmpty)
            .toSet()
            .toList()
          ..sort();

    final ssidSummaries = wifiSsidSummaries(allRows);

    final query = _searchCtrl.text.trim().toLowerCase();
    final filtered = allRows
        .where((r) {
          if (_apFilter != null && r.deviceId != _apFilter) return false;
          if (_ssidFilter != 'all' && r.station.ssid != _ssidFilter) {
            return false;
          }
          if (_bandFilter != 'all' && r.station.band != _bandFilter) {
            return false;
          }
          if (_gradeFilter != 'all' && r.station.signalGrade != _gradeFilter) {
            return false;
          }
          final watched = watchedByMac[r.station.mac.toLowerCase()];
          if (_watchedOnly && watched == null) return false;
          if (query.isNotEmpty) {
            final hay =
                '${r.displayName} ${r.station.mac} ${r.station.ip ?? ''} ${r.station.ssid ?? ''} ${r.deviceName} ${watched?.name ?? ''}'
                    .toLowerCase();
            if (!hay.contains(query)) return false;
          }
          return true;
        })
        .toList(growable: false);

    final activeFilterCount =
        (_apFilter != null ? 1 : 0) +
        (_ssidFilter != 'all' ? 1 : 0) +
        (_bandFilter != 'all' ? 1 : 0) +
        (_gradeFilter != 'all' ? 1 : 0) +
        (_watchedOnly ? 1 : 0);

    final activeApName = _apFilter != null
        ? wifi.devices
              .where((d) => d.deviceId == _apFilter)
              .firstOrNull
              ?.deviceName
        : null;

    final activeChips = <ActiveFilterChipData>[
      if (activeApName != null)
        ActiveFilterChipData(
          label: 'AP: $activeApName',
          onDeleted: () => setState(() => _apFilter = null),
        ),
      if (_ssidFilter != 'all')
        ActiveFilterChipData(
          label: 'SSID: $_ssidFilter',
          onDeleted: () => setState(() => _ssidFilter = 'all'),
        ),
      if (_bandFilter != 'all')
        ActiveFilterChipData(
          label: _bandFilter,
          onDeleted: () => setState(() => _bandFilter = 'all'),
        ),
      if (_gradeFilter != 'all')
        ActiveFilterChipData(
          label: 'Sinal: ${wifiGradeLabel(_gradeFilter)}',
          onDeleted: () => setState(() => _gradeFilter = 'all'),
        ),
      if (_watchedOnly)
        ActiveFilterChipData(
          label: 'Vigiados',
          onDeleted: () => setState(() => _watchedOnly = false),
        ),
    ];

    final emptyScenario = classifyWifiHubEmptyScenario(
      wifi: wifi,
      sources: sources,
      filteredRowCount: filtered.length,
    );
    final showFilterBar =
        allRows.isNotEmpty || activeFilterCount > 0 || query.isNotEmpty;
    final canAddRouter =
        canManagePlugins && sources.activeFleetEntries.isNotEmpty;
    final showingInlineNoApsCta =
        (_tabIndex == 0 || _tabIndex == 1) &&
        filtered.isEmpty &&
        emptyScenario == WifiHubEmptyScenario.noApsConfigured;
    final showHeaderAddRouter = canAddRouter && !showingInlineNoApsCta;
    final configuredApsCount = sources.totalConfiguredAps;
    final hasStatusStrip = wifi.watched.isNotEmpty || configuredApsCount > 0;

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;
        final semantics = context.semanticColors;
        final tabs = <AppTabItem>[
          AppTabItem(
            label: 'Clientes',
            icon: Icons.list,
            count: filtered.length,
          ),
          const AppTabItem(label: 'Mapa de Sinal', icon: Icons.radar),
          AppTabItem(
            label: 'APs e Redes',
            icon: Icons.router_outlined,
            count: configuredApsCount > 0 ? configuredApsCount : null,
          ),
        ];

        return NestedScrollView(
          physics: _isMapTab ? const NeverScrollableScrollPhysics() : null,
          headerSliverBuilder: (context, innerBoxIsScrolled) => <Widget>[
            SliverToBoxAdapter(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  if (isCompact)
                    Row(
                      children: <Widget>[
                        Expanded(
                          child: Text(
                            'Central Wi-Fi',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.textTheme.titleLarge?.copyWith(
                              fontWeight: FontWeight.w800,
                            ),
                          ),
                        ),
                        if (showHeaderAddRouter)
                          IconButton(
                            tooltip: 'Adicionar roteador/AP',
                            style: IconButton.styleFrom(
                              backgroundColor: semantics.pluginContainer,
                              foregroundColor: semantics.onPluginContainer,
                            ),
                            onPressed: () => openAddWifiRouterFlow(
                              context,
                              ref,
                              sources.activeFleetEntries,
                              onAdded: _handleFleetChanged,
                            ),
                            icon: const Icon(Icons.add, size: 20),
                          ),
                        if (canWrite)
                          IconButton(
                            tooltip: 'Atualizar APs',
                            onPressed: wifi.requesting
                                ? null
                                : () => ref
                                      .read(wifiClientsProvider.notifier)
                                      .refresh(),
                            icon: wifi.requesting || wifi.isReading
                                ? const SizedBox(
                                    width: 18,
                                    height: 18,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                    ),
                                  )
                                : const Icon(Icons.refresh),
                          ),
                        PopupMenuButton<String>(
                          tooltip: 'Mais ações',
                          icon: const Icon(Icons.more_vert),
                          onSelected: (value) {
                            if (value == 'qr') {
                              showWifiQrSheet(
                                context,
                                initialSsid: ssids.firstOrNull ?? '',
                              );
                            } else if (value == 'fleet') {
                              _goToFleetTab();
                            } else if (value == 'settings') {
                              router?.go('/settings?tab=wifi');
                            }
                          },
                          itemBuilder: (_) => const <PopupMenuEntry<String>>[
                            PopupMenuItem<String>(
                              value: 'fleet',
                              child: ListTile(
                                dense: true,
                                contentPadding: EdgeInsets.zero,
                                leading: Icon(Icons.router_outlined),
                                title: Text('APs e Redes'),
                              ),
                            ),
                            PopupMenuItem<String>(
                              value: 'qr',
                              child: ListTile(
                                dense: true,
                                contentPadding: EdgeInsets.zero,
                                leading: Icon(Icons.qr_code_2),
                                title: Text('QR Wi-Fi'),
                              ),
                            ),
                            PopupMenuItem<String>(
                              value: 'settings',
                              child: ListTile(
                                dense: true,
                                contentPadding: EdgeInsets.zero,
                                leading: Icon(Icons.tune),
                                title: Text('Preferências de coleta / RF'),
                              ),
                            ),
                          ],
                        ),
                      ],
                    )
                  else
                    SearchFilterHeader(
                      title: 'Central Wi-Fi',
                      subtitle:
                          'Clientes ao vivo via SSE, mapa radial de sinal e gestão de roteadores e redes via plugins',
                      actions: <Widget>[
                        if (showHeaderAddRouter)
                          FilledButton.icon(
                            style: FilledButton.styleFrom(
                              backgroundColor: semantics.plugin,
                              foregroundColor: semantics.onPlugin,
                            ),
                            onPressed: () => openAddWifiRouterFlow(
                              context,
                              ref,
                              sources.activeFleetEntries,
                              onAdded: _handleFleetChanged,
                            ),
                            icon: const Icon(Icons.add, size: 18),
                            label: const Text('Adicionar roteador/AP'),
                          ),
                        OutlinedButton.icon(
                          onPressed: () => showWifiQrSheet(
                            context,
                            initialSsid: ssids.firstOrNull ?? '',
                          ),
                          icon: const Icon(Icons.qr_code_2, size: 18),
                          label: const Text('QR Wi-Fi'),
                        ),
                        OutlinedButton.icon(
                          onPressed: () => router?.go('/settings?tab=wifi'),
                          icon: const Icon(Icons.tune, size: 18),
                          label: const Text('Preferências RF'),
                        ),
                        if (canWrite)
                          FilledButton.tonalIcon(
                            onPressed: wifi.requesting
                                ? null
                                : () => ref
                                      .read(wifiClientsProvider.notifier)
                                      .refresh(),
                            icon: wifi.requesting || wifi.isReading
                                ? const SizedBox(
                                    width: 16,
                                    height: 16,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                    ),
                                  )
                                : const Icon(Icons.refresh, size: 18),
                            label: const Text('Atualizar APs'),
                          ),
                      ],
                    ),
                  if (hasStatusStrip) ...<Widget>[
                    const SizedBox(height: 8),
                    SingleChildScrollView(
                      scrollDirection: Axis.horizontal,
                      child: Row(
                        children: <Widget>[
                          if (configuredApsCount > 0)
                            Padding(
                              padding: const EdgeInsets.only(right: 8),
                              child: InkWell(
                                borderRadius: BorderRadius.circular(20),
                                onTap: _goToFleetTab,
                                child: SemanticChip(
                                  label: countNoun(
                                    configuredApsCount,
                                    'AP configurado',
                                    'APs configurados',
                                  ),
                                  tone: SemanticTone.plugin,
                                  icon: Icons.router_outlined,
                                  compact: true,
                                ),
                              ),
                            ),
                          if (sources.totalMissingAccessAps > 0)
                            Padding(
                              padding: const EdgeInsets.only(right: 8),
                              child: InkWell(
                                borderRadius: BorderRadius.circular(20),
                                onTap: _goToFleetTab,
                                child: SemanticChip(
                                  label: countNoun(
                                    sources.totalMissingAccessAps,
                                    'AP sem acesso',
                                    'APs sem acesso',
                                  ),
                                  tone: SemanticTone.warning,
                                  icon: Icons.vpn_key_outlined,
                                  compact: true,
                                ),
                              ),
                            ),
                          for (final w in wifi.watched)
                            Padding(
                              padding: const EdgeInsets.only(right: 8),
                              child: SemanticChip(
                                label: wifiWatchedLabel(w),
                                tone: switch (w.state) {
                                  'online' ||
                                  'connected' => SemanticTone.success,
                                  'pending' => SemanticTone.info,
                                  _ => SemanticTone.error,
                                },
                                icon: Icons.star,
                                compact: true,
                              ),
                            ),
                        ],
                      ),
                    ),
                  ],
                  WifiReadProblemsPanel(summaryOnly: _isMapTab),
                  const SizedBox(height: 8),
                ],
              ),
            ),
            AppTabBar.pinned(
              controller: _tabController,
              accentTone: SemanticTone.plugin,
              tabs: tabs,
            ),
          ],
          body: TabBarView(
            controller: _tabController,
            physics: const NeverScrollableScrollPhysics(),
            children: <Widget>[
              // ── Tab 1: Clientes (Lista) ──
              CustomScrollView(
                slivers: <Widget>[
                  if (showFilterBar)
                    SliverPadding(
                      padding: const EdgeInsets.only(top: 10, bottom: 10),
                      sliver: SliverToBoxAdapter(
                        child: UnifiedFilterBar(
                          searchController: _searchCtrl,
                          searchHint: 'Buscar MAC, IP, hostname ou SSID...',
                          onSearchChanged: (_) => setState(() {}),
                          activeFilterCount: activeFilterCount,
                          filterSheetTitle: 'Filtros da Central Wi-Fi',
                          filterSheetBuilder: (sheetCtx, setSheet) => Column(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: <Widget>[
                              if (wifi.devices.isNotEmpty ||
                                  ssids.isNotEmpty) ...<Widget>[
                                ResponsiveFieldRow(
                                  breakpoint: 480,
                                  children: <Widget>[
                                    if (wifi.devices.isNotEmpty)
                                      AppDropdownFormField<int?>(
                                        initialValue:
                                            wifi.devices.any(
                                              (ap) => ap.deviceId == _apFilter,
                                            )
                                            ? _apFilter
                                            : null,
                                        decoration: const InputDecoration(
                                          labelText: 'AP',
                                        ),
                                        items: <DropdownMenuItem<int?>>[
                                          const DropdownMenuItem<int?>(
                                            value: null,
                                            child: Text(
                                              'Todos os APs',
                                              overflow: TextOverflow.ellipsis,
                                            ),
                                          ),
                                          for (final ap in wifi.devices)
                                            DropdownMenuItem<int?>(
                                              value: ap.deviceId,
                                              child: Text(
                                                ap.deviceName,
                                                overflow: TextOverflow.ellipsis,
                                              ),
                                            ),
                                        ],
                                        onChanged: (v) {
                                          setState(() => _apFilter = v);
                                          setSheet(() {});
                                        },
                                      ),
                                    if (ssids.isNotEmpty)
                                      AppDropdownFormField<String>(
                                        initialValue:
                                            ssids.contains(_ssidFilter)
                                            ? _ssidFilter
                                            : 'all',
                                        decoration: const InputDecoration(
                                          labelText: 'SSID',
                                        ),
                                        items: <DropdownMenuItem<String>>[
                                          const DropdownMenuItem<String>(
                                            value: 'all',
                                            child: Text(
                                              'Todos SSIDs',
                                              overflow: TextOverflow.ellipsis,
                                            ),
                                          ),
                                          for (final s in ssids)
                                            DropdownMenuItem<String>(
                                              value: s,
                                              child: Text(
                                                s,
                                                overflow: TextOverflow.ellipsis,
                                              ),
                                            ),
                                        ],
                                        onChanged: (v) {
                                          setState(
                                            () => _ssidFilter = v ?? 'all',
                                          );
                                          setSheet(() {});
                                        },
                                      ),
                                  ],
                                ),
                                const SizedBox(height: 12),
                              ],
                              ResponsiveFieldRow(
                                breakpoint: 480,
                                children: <Widget>[
                                  AppDropdownFormField<String>(
                                    initialValue: _gradeFilter,
                                    decoration: const InputDecoration(
                                      labelText: 'Sinal',
                                    ),
                                    items: const <DropdownMenuItem<String>>[
                                      DropdownMenuItem(
                                        value: 'all',
                                        child: Text(
                                          'Todos',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: 'excellent',
                                        child: Text(
                                          'Excelente',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: 'good',
                                        child: Text(
                                          'Bom',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: 'fair',
                                        child: Text(
                                          'Regular',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: 'poor',
                                        child: Text(
                                          'Fraco',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: 'critical',
                                        child: Text(
                                          'Crítico',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                    ],
                                    onChanged: (v) {
                                      setState(() => _gradeFilter = v ?? 'all');
                                      setSheet(() {});
                                    },
                                  ),
                                  AppDropdownFormField<String>(
                                    initialValue: _bandFilter,
                                    decoration: const InputDecoration(
                                      labelText: 'Banda',
                                    ),
                                    items: const <DropdownMenuItem<String>>[
                                      DropdownMenuItem(
                                        value: 'all',
                                        child: Text(
                                          'Todas bandas',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: '2g',
                                        child: Text(
                                          '2.4 GHz',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: '5g',
                                        child: Text(
                                          '5 GHz',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                      DropdownMenuItem(
                                        value: '6g',
                                        child: Text(
                                          '6 GHz',
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                      ),
                                    ],
                                    onChanged: (v) {
                                      setState(() => _bandFilter = v ?? 'all');
                                      setSheet(() {});
                                    },
                                  ),
                                ],
                              ),
                              const SizedBox(height: 8),
                              SwitchListTile(
                                contentPadding: EdgeInsets.zero,
                                title: const Text('Apenas aparelhos vigiados'),
                                value: _watchedOnly,
                                onChanged: (v) {
                                  setState(() => _watchedOnly = v);
                                  setSheet(() {});
                                },
                              ),
                            ],
                          ),
                          onClearFilters: _clearFilters,
                          activeChips: activeChips,
                        ),
                      ),
                    ),
                  if (ssidSummaries.length > 1)
                    SliverPadding(
                      padding: const EdgeInsets.only(bottom: 10),
                      sliver: SliverToBoxAdapter(
                        child: _SsidSummaryStrip(
                          summaries: ssidSummaries,
                          selected: _ssidFilter,
                          onSelected: (ssid) => setState(
                            () => _ssidFilter = _ssidFilter == ssid
                                ? 'all'
                                : ssid,
                          ),
                        ),
                      ),
                    ),
                  if (filtered.isEmpty)
                    SliverToBoxAdapter(
                      child: WifiHubEmptyState(
                        scenario: emptyScenario,
                        wifi: wifi,
                        sources: sources,
                        onClearFilters: _clearFilters,
                        onOpenFleetTab: _goToFleetTab,
                        onRouterAdded: _handleFleetChanged,
                        onRetrySources: () => _hydrateSources(force: true),
                        scrollable: false,
                      ),
                    )
                  else
                    SliverPadding(
                      padding: const EdgeInsets.only(bottom: 16),
                      sliver: SliverList.separated(
                        itemCount: filtered.length,
                        separatorBuilder: (_, _) => const SizedBox(height: 8),
                        itemBuilder: (context, index) {
                          final row = filtered[index];
                          final st = row.station;
                          final watched = watchedByMac[st.mac.toLowerCase()];
                          return Card(
                            elevation: 2,
                            child: ListTile(
                              onTap: () => _openStationInspector(row),
                              leading: SemanticChip(
                                label: formatSignalDbm(st.signalDbm),
                                tone: wifiSignalTone(st.signalDbm),
                                compact: true,
                              ),
                              title: Row(
                                children: <Widget>[
                                  if (watched != null) ...<Widget>[
                                    Icon(
                                      Icons.star,
                                      size: 16,
                                      color: context.semanticColors.warning,
                                    ),
                                    const SizedBox(width: 4),
                                  ],
                                  Expanded(
                                    child: Text(
                                      watched?.name ?? row.displayName,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: const TextStyle(
                                        fontWeight: FontWeight.w700,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                              subtitle: Padding(
                                padding: const EdgeInsets.only(top: 4),
                                child: Wrap(
                                  spacing: 6,
                                  runSpacing: 4,
                                  crossAxisAlignment: WrapCrossAlignment.center,
                                  children: <Widget>[
                                    SemanticChip(
                                      label: st.ssid ?? 'Rede desconhecida',
                                      tone: SemanticTone.primary,
                                      icon: Icons.wifi,
                                      compact: true,
                                    ),
                                    Text(
                                      '${wifiBandLabel(st.band)} · ${row.deviceName}'
                                      '${st.ip != null ? ' · ${st.ip}' : ''}',
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                    ),
                                  ],
                                ),
                              ),
                              trailing:
                                  (st.txRateBps != null || st.distance != null)
                                  ? Column(
                                      mainAxisSize: MainAxisSize.min,
                                      mainAxisAlignment:
                                          MainAxisAlignment.center,
                                      crossAxisAlignment:
                                          CrossAxisAlignment.end,
                                      children: <Widget>[
                                        if (st.txRateBps != null)
                                          Text(
                                            formatBps(st.txRateBps),
                                            style: context.textTheme.labelMedium
                                                ?.copyWith(
                                                  fontWeight: FontWeight.w700,
                                                ),
                                          ),
                                        if (st.distance != null)
                                          Tooltip(
                                            message: wifiConfidenceLabel(
                                              st.distance!.confidence,
                                            ),
                                            child: Row(
                                              mainAxisSize: MainAxisSize.min,
                                              children: <Widget>[
                                                if (st
                                                    .distance!
                                                    .operatorCalibrated) ...<
                                                  Widget
                                                >[
                                                  Icon(
                                                    Icons.verified,
                                                    size: 12,
                                                    color: context
                                                        .semanticColors
                                                        .success,
                                                  ),
                                                  const SizedBox(width: 2),
                                                ],
                                                Text(
                                                  formatDistanceRange(
                                                    st.distance!.minM,
                                                    st.distance!.maxM,
                                                  ),
                                                  style: context
                                                      .textTheme
                                                      .labelSmall,
                                                ),
                                              ],
                                            ),
                                          ),
                                      ],
                                    )
                                  : null,
                            ),
                          );
                        },
                      ),
                    ),
                ],
              ),
              // ── Tab 2: Mapa Radial Interativo (com `interest=wifi`) ──
              Padding(
                padding: const EdgeInsets.only(top: 10, bottom: 10),
                child: WifiSignalMapView(
                  snapshots: wifi.devices,
                  recentRoams: wifi.roams,
                  watchedByMac: watchedByMac,
                  onTapStation: _openStationInspector,
                  emptyState: WifiHubEmptyState(
                    scenario: emptyScenario,
                    wifi: wifi,
                    sources: sources,
                    onClearFilters: _clearFilters,
                    onOpenFleetTab: _goToFleetTab,
                    onRouterAdded: _handleFleetChanged,
                    onRetrySources: () => _hydrateSources(force: true),
                    isMapContext: true,
                  ),
                ),
              ),
              // ── Tab 3: APs e Redes (alimentado pelos provedores Wi-Fi via contrato) ──
              WifiHubFleetTab(
                wifi: wifi,
                sources: sources,
                onFleetChanged: _handleFleetChanged,
                onRetrySources: () => _hydrateSources(force: true),
              ),
            ],
          ),
        );
      },
    );
  }
}

/// Os SSIDs com aparelhos agora: quantos em cada rede e quantos pedem
/// atenção. Tocar filtra a lista pela rede (de novo, limpa).
class _SsidSummaryStrip extends StatelessWidget {
  const _SsidSummaryStrip({
    required this.summaries,
    required this.selected,
    required this.onSelected,
  });

  final List<WifiSsidSummary> summaries;
  final String selected;
  final ValueChanged<String> onSelected;

  @override
  Widget build(BuildContext context) {
    return SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      child: Row(
        children: <Widget>[
          for (final summary in summaries)
            Padding(
              padding: const EdgeInsets.only(right: 8),
              child: Tooltip(
                message:
                    '${countNoun(summary.apCount, 'AP', 'APs')} · '
                    '${countNoun(summary.attention, 'aparelho pedindo', 'aparelhos pedindo')} atenção',
                child: SemanticChip(
                  label:
                      '${summary.ssid} · ${summary.clients}'
                      '${summary.attention > 0 ? ' (${summary.attention} com atenção)' : ''}',
                  tone: summary.attention > 0
                      ? SemanticTone.warning
                      : SemanticTone.primary,
                  icon: Icons.wifi,
                  filled: selected == summary.ssid,
                  onTap: () => onSelected(summary.ssid),
                ),
              ),
            ),
        ],
      ),
    );
  }
}
