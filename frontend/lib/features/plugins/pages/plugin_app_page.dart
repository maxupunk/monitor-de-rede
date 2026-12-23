import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_device_action_tab.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_items_tab.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_app_tabs.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_helpers.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_settings_form.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart'
    show formatCandidateStatusMessage;
export 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_add_sheet.dart'
    show PluginFleetAddSheet, showPluginFleetAddSheet;

/// Página `/apps/:id` (`area: ProductArea.network`) — Aplicativo de frota de um plugin.
/// Usa obrigatoriamente `SemanticTone.plugin` (teal) em todos os destaques e abas.
class PluginAppPage extends ConsumerStatefulWidget {
  const PluginAppPage({super.key, required this.pluginId});

  final int pluginId;

  @override
  ConsumerState<PluginAppPage> createState() => _PluginAppPageState();
}

class _PluginAppPageState extends ConsumerState<PluginAppPage> {
  Map<String, dynamic> _fleetSettingsDraft = <String, dynamic>{};
  bool _hydratedSettings = false;

  /// O operador já mexeu na configuração: uma recarga não a sobrescreve.
  bool _editedSettings = false;
  PluginDetail? _detailForAbout;
  PluginAppsNotifier? _appsNotifier;

  @override
  void initState() {
    super.initState();
    _appsNotifier = ref.read(pluginAppsProvider.notifier);
    WidgetsBinding.instance.addPostFrameCallback((_) => _load());
  }

  @override
  void didUpdateWidget(covariant PluginAppPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.pluginId != widget.pluginId) {
      _appsNotifier?.forgetLaunched(oldWidget.pluginId);
      _hydratedSettings = false;
      _editedSettings = false;
      _detailForAbout = null;
      WidgetsBinding.instance.addPostFrameCallback((_) => _load());
    }
  }

  @override
  void dispose() {
    _appsNotifier?.forgetLaunched(widget.pluginId);
    super.dispose();
  }

  Future<void> _load() async {
    await ref.read(pluginAppsProvider.notifier).loadFleet(widget.pluginId);
    if (!mounted) return;
    final fleet = ref.read(pluginAppsProvider).fleets[widget.pluginId];
    if (fleet == null) return;
    if (!_editedSettings) {
      setState(() {
        _fleetSettingsDraft = Map<String, dynamic>.from(
          fleet.settings ?? pluginSchemaDefaults(fleet.plugin.settings?.fleet),
        );
        _hydratedSettings = true;
      });
    }
    maybeAutoReadPluginFleetStatus(ref, widget.pluginId, fleet);
    _loadAbout();
  }

  Future<void> _loadAbout() async {
    final pluginId = widget.pluginId;
    try {
      final detail = await ref
          .read(pluginsProvider.notifier)
          .fetchDetail(pluginId);
      // Trocou de aplicativo enquanto carregava: o texto é do anterior.
      if (mounted && widget.pluginId == pluginId) {
        setState(() => _detailForAbout = detail);
      }
    } catch (_) {}
  }

  Future<void> _runFleetOp(
    Future<void> Function() op, {
    String? successMessage,
  }) => runPluginFleetOp(context, op, successMessage: successMessage);

  Future<void> _refreshFleetStatus(FleetView fleet) =>
      _runFleetOp(() => refreshPluginFleetStatus(ref, widget.pluginId, fleet));

  @override
  Widget build(BuildContext context) {
    final appsState = ref.watch(pluginAppsProvider);
    final isAdmin = ref.watch(authProvider).canManagePlugins;
    final fleet = appsState.fleets[widget.pluginId];
    final fleetError = appsState.fleetError(widget.pluginId);

    if (appsState.isFleetLoading(widget.pluginId) && fleet == null) {
      return const LoadingStateView(message: 'Carregando aplicativo...');
    }
    if (fleet == null) {
      return ErrorStateView(
        message: fleetError ?? 'Aplicativo não encontrado.',
        retryLabel: 'Tentar de novo',
        onRetry: _load,
      );
    }

    if (!_hydratedSettings) {
      _fleetSettingsDraft = Map<String, dynamic>.from(
        fleet.settings ?? pluginSchemaDefaults(fleet.plugin.settings?.fleet),
      );
      _hydratedSettings = true;
    }

    final plugin = fleet.plugin;
    final fleetSpec = plugin.fleet;
    final listSpec = fleetSpec?.list;
    final statusAction = fleetSpec?.statusAction;
    final latestStatus = statusAction != null
        ? appsState.latestBatch(widget.pluginId, statusAction)
        : null;

    final deviceAction = fleetActionOf(plugin, fleetSpec?.deviceAction);
    final tabs = <({String id, String label, IconData icon})>[
      if (listSpec != null)
        (id: 'items', label: listSpec.title, icon: Icons.view_list_outlined),
      if (deviceAction != null)
        (id: 'device', label: deviceAction.title, icon: Icons.tune),
      (
        id: 'members',
        label: 'Equipamentos (${fleet.members.length})',
        icon: Icons.devices_outlined,
      ),
      if (toolsOf(fleetSpec).isNotEmpty)
        (id: 'tools', label: 'Avançado', icon: Icons.build_outlined),
      if (plugin.settings?.fleet != null)
        (id: 'settings', label: 'Configuração', icon: Icons.tune),
      (
        id: 'history',
        label: 'Histórico (${fleet.batches.length})',
        icon: Icons.history,
      ),
      (id: 'about', label: 'Como usar', icon: Icons.help_outline),
    ];

    final isCompact = MediaQuery.sizeOf(context).width < 680;
    final hasOverflowActions = plugin.wifi || isAdmin;

    return DefaultTabController(
      key: ValueKey<String>('plugin-app-${widget.pluginId}-${tabs.length}'),
      length: tabs.length,
      child: NestedScrollView(
        headerSliverBuilder: (context, innerBoxIsScrolled) => <Widget>[
          SliverToBoxAdapter(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                if (isCompact)
                  _buildCompactHeader(
                    context,
                    fleet,
                    plugin,
                    fleetSpec,
                    latestStatus,
                    statusAction,
                    isAdmin,
                    hasOverflowActions,
                  )
                else
                  _buildDesktopHeader(
                    context,
                    fleet,
                    plugin,
                    fleetSpec,
                    latestStatus,
                    statusAction,
                    isAdmin,
                  ),
                if (fleetError != null) ...<Widget>[
                  const SizedBox(height: 10),
                  NestedPanel(
                    tone: SemanticTone.error,
                    child: Text(fleetError),
                  ),
                ],
                if (plugin.status != 'active') ...<Widget>[
                  const SizedBox(height: 10),
                  NestedPanel(
                    tone: SemanticTone.warning,
                    child: Wrap(
                      spacing: 10,
                      runSpacing: 8,
                      alignment: WrapAlignment.spaceBetween,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: <Widget>[
                        Text(
                          'Este plugin está "${pluginEffectiveStatusPresentation(plugin.status, isNeverActivatedBuiltin: plugin.isNeverActivatedBuiltin).label}". Ative-o para uso completo.',
                        ),
                        if (isAdmin &&
                            (plugin.status == 'disabled' ||
                                plugin.status == 'tested'))
                          FilledButton.tonalIcon(
                            onPressed: () => _runFleetOp(
                              () async {
                                final step = plugin.status == 'tested'
                                    ? 'promote'
                                    : 'enable';
                                await ref
                                    .read(pluginsProvider.notifier)
                                    .lifecycle(plugin.id, step);
                                await ref
                                    .read(pluginAppsProvider.notifier)
                                    .loadFleet(widget.pluginId);
                              },
                              successMessage:
                                  'Plugin "${plugin.name}" ativado.',
                            ),
                            icon: const Icon(
                              Icons.power_settings_new,
                              size: 16,
                            ),
                            label: const Text('Ativar agora'),
                          ),
                      ],
                    ),
                  ),
                ],
                const SizedBox(height: 8),
              ],
            ),
          ),
          AppTabBar.pinned(
            accentTone: SemanticTone.plugin,
            tabs: <AppTabItem>[
              for (final t in tabs) AppTabItem(label: t.label, icon: t.icon),
            ],
          ),
        ],
        body: Padding(
          padding: const EdgeInsets.only(top: 12),
          child: TabBarView(
            children: tabs
                .map((t) {
                  return switch (t.id) {
                    'items' => PluginAppItemsTab(
                      fleet: fleet,
                      listSpec: listSpec!,
                      latestStatus: latestStatus,
                      isAdmin: isAdmin,
                    ),
                    'device' => PluginAppDeviceActionTab(
                      fleet: fleet,
                      latestStatus: latestStatus,
                      isAdmin: isAdmin,
                    ),
                    'members' => PluginAppMembersTab(
                      pluginId: widget.pluginId,
                      fleet: fleet,
                      appsState: appsState,
                      isAdmin: isAdmin,
                      runFleetOp: _runFleetOp,
                    ),
                    'tools' => PluginAppToolsTab(
                      fleet: fleet,
                      isAdmin: isAdmin,
                    ),
                    'settings' => _buildSettingsTab(context, fleet, isAdmin),
                    'history' => PluginAppHistoryTab(
                      fleet: fleet,
                      appsState: appsState,
                      isAdmin: isAdmin,
                      runFleetOp: _runFleetOp,
                    ),
                    _ => PluginAppAboutTab(
                      fleet: fleet,
                      detail: _detailForAbout,
                    ),
                  };
                })
                .toList(growable: false),
          ),
        ),
      ),
    );
  }

  Widget _buildCompactHeader(
    BuildContext context,
    FleetView fleet,
    PluginSummary plugin,
    PluginFleetSpec? fleetSpec,
    PluginBatchView? latestStatus,
    String? statusAction,
    bool isAdmin,
    bool hasOverflowActions,
  ) {
    return Row(
      crossAxisAlignment: CrossAxisAlignment.center,
      children: <Widget>[
        Container(
          width: 40,
          height: 40,
          decoration: BoxDecoration(
            color: context.semanticColors.pluginContainer,
            borderRadius: BorderRadius.circular(10),
          ),
          child: Icon(
            plugin.wifi ? Icons.wifi_tethering : Icons.apps,
            size: 20,
            color: context.semanticColors.onPluginContainer,
          ),
        ),
        const SizedBox(width: 10),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              Text(
                fleetSpec?.title ?? plugin.name,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: context.textTheme.titleMedium?.copyWith(
                  fontWeight: FontWeight.w800,
                ),
              ),
              const SizedBox(height: 3),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  SemanticChip(
                    label: pluginKindPresentation(
                      PluginKind.general,
                    ).shortLabel,
                    tone: SemanticTone.plugin,
                    icon: Icons.apps,
                    compact: true,
                  ),
                  SemanticChip(
                    label: countNoun(
                      fleet.members.length,
                      'equipamento',
                      'equipamentos',
                    ),
                    tone: SemanticTone.plugin,
                    compact: true,
                  ),
                  if (latestStatus?.finishedAt != null)
                    Text(
                      'Lido ${formatRelativeTime(latestStatus!.finishedAt)}',
                      style: context.textTheme.labelSmall?.copyWith(
                        color: context.colorScheme.onSurfaceVariant,
                      ),
                    ),
                ],
              ),
            ],
          ),
        ),
        if (isAdmin && statusAction != null)
          IconButton(
            tooltip: 'Atualizar',
            visualDensity: VisualDensity.compact,
            style: IconButton.styleFrom(
              backgroundColor: context.semanticColors.plugin,
              foregroundColor: context.semanticColors.onPlugin,
            ),
            onPressed:
                ref
                    .watch(pluginAppsProvider)
                    .hasRunningBatch(widget.pluginId, statusAction)
                ? null
                : () => _refreshFleetStatus(fleet),
            icon: const Icon(Icons.refresh, size: 19),
          ),
        if (hasOverflowActions)
          PopupMenuButton<String>(
            tooltip: 'Mais ações',
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints(minWidth: 36, minHeight: 36),
            onSelected: (cmd) {
              if (cmd == 'wifi') {
                context.go('/wifi');
              } else if (cmd == 'plugins') {
                context.go('/plugins');
              }
            },
            itemBuilder: (_) => <PopupMenuEntry<String>>[
              if (plugin.wifi)
                const PopupMenuItem<String>(
                  value: 'wifi',
                  child: ListTile(
                    dense: true,
                    leading: Icon(Icons.wifi),
                    title: Text('Sinais e clientes'),
                  ),
                ),
              if (isAdmin)
                const PopupMenuItem<String>(
                  value: 'plugins',
                  child: ListTile(
                    dense: true,
                    leading: Icon(Icons.extension_outlined),
                    title: Text('Biblioteca de plugins'),
                  ),
                ),
            ],
          ),
      ],
    );
  }

  Widget _buildDesktopHeader(
    BuildContext context,
    FleetView fleet,
    PluginSummary plugin,
    PluginFleetSpec? fleetSpec,
    PluginBatchView? latestStatus,
    String? statusAction,
    bool isAdmin,
  ) {
    return Row(
      crossAxisAlignment: CrossAxisAlignment.center,
      children: <Widget>[
        Container(
          width: 42,
          height: 42,
          decoration: BoxDecoration(
            color: context.semanticColors.pluginContainer,
            borderRadius: BorderRadius.circular(10),
          ),
          child: Icon(
            plugin.wifi ? Icons.wifi_tethering : Icons.apps,
            color: context.semanticColors.onPluginContainer,
          ),
        ),
        const SizedBox(width: 12),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Wrap(
                spacing: 8,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  Text(
                    fleetSpec?.title ?? plugin.name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.textTheme.headlineSmall?.copyWith(
                      fontWeight: FontWeight.w800,
                    ),
                  ),
                  SemanticChip(
                    label: pluginKindPresentation(PluginKind.general).label,
                    tone: SemanticTone.plugin,
                    icon: Icons.apps,
                    compact: true,
                  ),
                  SemanticChip(
                    label: countNoun(
                      fleet.members.length,
                      'equipamento',
                      'equipamentos',
                    ),
                    tone: SemanticTone.plugin,
                    compact: true,
                  ),
                  if (latestStatus?.finishedAt != null)
                    SemanticChip(
                      label:
                          'Última leitura ${formatRelativeTime(latestStatus!.finishedAt)}',
                      tone: SemanticTone.info,
                      compact: true,
                    ),
                ],
              ),
              if (plugin.description != null) ...<Widget>[
                const SizedBox(height: 2),
                Text(
                  plugin.description!,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.colorScheme.onSurfaceVariant,
                  ),
                ),
              ],
            ],
          ),
        ),
        const SizedBox(width: 12),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (plugin.wifi)
              OutlinedButton.icon(
                onPressed: () => context.go('/wifi'),
                icon: const Icon(Icons.wifi, size: 18),
                label: const Text('Sinais e clientes'),
              ),
            if (isAdmin && statusAction != null)
              FilledButton.icon(
                style: FilledButton.styleFrom(
                  backgroundColor: context.semanticColors.plugin,
                  foregroundColor: context.semanticColors.onPlugin,
                ),
                onPressed:
                    ref
                        .watch(pluginAppsProvider)
                        .hasRunningBatch(widget.pluginId, statusAction)
                    ? null
                    : () => _refreshFleetStatus(fleet),
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text('Atualizar'),
              ),
            if (isAdmin)
              OutlinedButton.icon(
                style: OutlinedButton.styleFrom(
                  foregroundColor: context.semanticColors.plugin,
                  side: BorderSide(color: context.semanticColors.plugin),
                ),
                onPressed: () => context.go('/plugins'),
                icon: const Icon(Icons.extension_outlined, size: 18),
                label: const Text('Plugins'),
              ),
          ],
        ),
      ],
    );
  }

  Widget _buildSettingsTab(
    BuildContext context,
    FleetView fleet,
    bool isAdmin,
  ) {
    return SingleChildScrollView(
      child: SectionCard(
        title: 'Configuração desejada da frota',
        subtitle:
            'Salvar guarda os valores desejados no NetMonitor sem alterar os equipamentos imediatamente.',
        icon: Icons.tune,
        iconTone: SemanticTone.plugin,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            PluginSettingsForm(
              schema: fleet.plugin.settings?.fleet,
              values: _fleetSettingsDraft,
              readOnly: !isAdmin,
              onChanged: (next) => setState(() {
                _fleetSettingsDraft = next;
                _editedSettings = true;
              }),
            ),
            if (isAdmin) ...<Widget>[
              const SizedBox(height: 14),
              Align(
                alignment: Alignment.centerRight,
                child: FilledButton.icon(
                  onPressed: () => _runFleetOp(() async {
                    final saved = await ref
                        .read(pluginAppsProvider.notifier)
                        .saveFleetSettings(
                          widget.pluginId,
                          normalizePluginFormParams(
                            fleet.plugin.settings?.fleet,
                            _fleetSettingsDraft,
                            omitEmpty: false,
                          ),
                        );
                    if (!mounted) return;
                    setState(() {
                      _fleetSettingsDraft = saved;
                      _editedSettings = false;
                    });
                  }, successMessage: 'Configuração da frota salva.'),
                  icon: const Icon(Icons.save_outlined, size: 18),
                  label: const Text('Salvar configuração'),
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}
