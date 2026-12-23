import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_device_action_tab.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_items_tab.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_app_tabs.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_add_sheet.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_helpers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Visão embutida reutilizável de gestão de frota de um plugin (ex.: em `/wifi`).
///
/// Reaproveita integralmente `PluginAppMembersTab`, `PluginAppItemsTab`,
/// `PluginAppToolsTab` e `showPluginFleetAddSheet` (DRY absoluto) com cor fixa
/// de plugin (`SemanticTone.plugin`).
class PluginFleetEmbeddedView extends ConsumerStatefulWidget {
  const PluginFleetEmbeddedView({
    super.key,
    required this.pluginId,
    this.showAddAction = true,
    this.onFleetChanged,
  });

  final int pluginId;
  final bool showAddAction;
  final VoidCallback? onFleetChanged;

  @override
  ConsumerState<PluginFleetEmbeddedView> createState() =>
      _PluginFleetEmbeddedViewState();
}

class _PluginFleetEmbeddedViewState
    extends ConsumerState<PluginFleetEmbeddedView> {
  String _section = 'members';
  PluginAppsNotifier? _appsNotifier;

  @override
  void initState() {
    super.initState();
    _appsNotifier = ref.read(pluginAppsProvider.notifier);
    Future<void>.microtask(_ensureLoaded);
  }

  @override
  void didUpdateWidget(covariant PluginFleetEmbeddedView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.pluginId != widget.pluginId) {
      _appsNotifier?.forgetLaunched(oldWidget.pluginId);
      _section = 'members';
      Future<void>.microtask(_ensureLoaded);
    }
  }

  @override
  void dispose() {
    _appsNotifier?.forgetLaunched(widget.pluginId);
    super.dispose();
  }

  Future<void> _ensureLoaded() async {
    if (!mounted) return;
    var fleet = ref.read(pluginAppsProvider).fleets[widget.pluginId];
    if (fleet == null) {
      await ref.read(pluginAppsProvider.notifier).loadFleet(widget.pluginId);
      if (!mounted) return;
      fleet = ref.read(pluginAppsProvider).fleets[widget.pluginId];
    }
    if (fleet != null) {
      maybeAutoReadPluginFleetStatus(ref, widget.pluginId, fleet);
    }
  }

  Future<void> _runFleetOp(
    Future<void> Function() op, {
    String? successMessage,
  }) => runPluginFleetOp(context, op, successMessage: successMessage);

  Future<void> _openAddRouter(FleetView fleet) async {
    final title = fleet.plugin.fleet?.title ?? fleet.plugin.name;
    final added = await showPluginFleetAddSheet(
      context: context,
      pluginId: widget.pluginId,
      title: 'Adicionar roteador/AP · $title',
      subtitle:
          'Detecte o sistema operacional ou vincule equipamentos compatíveis.',
    );
    if (added && mounted) {
      widget.onFleetChanged?.call();
    }
  }

  @override
  Widget build(BuildContext context) {
    final appsState = ref.watch(pluginAppsProvider);
    final isAdmin = ref.watch(authProvider).canManagePlugins;
    final fleet = appsState.fleets[widget.pluginId];
    final fleetError = appsState.fleetError(widget.pluginId);
    final semantics = context.semanticColors;
    final router = GoRouter.maybeOf(context);

    if (appsState.isFleetLoading(widget.pluginId) && fleet == null) {
      return const LoadingStateView(
        message: 'Carregando roteadores e redes do provedor...',
      );
    }

    if (fleet == null) {
      return ErrorStateView(
        message:
            fleetError ??
            'Não foi possível carregar os dados deste provedor Wi-Fi.',
        retryLabel: 'Tentar de novo',
        onRetry: () =>
            ref.read(pluginAppsProvider.notifier).loadFleet(widget.pluginId),
      );
    }

    final plugin = fleet.plugin;
    final fleetSpec = plugin.fleet;
    final listSpec = fleetSpec?.list;
    final statusAction = fleetSpec?.statusAction;
    final hasTools = toolsOf(fleetSpec).isNotEmpty;
    final deviceAction = fleetActionOf(plugin, fleetSpec?.deviceAction);
    final latestStatus = statusAction != null
        ? appsState.latestBatch(widget.pluginId, statusAction)
        : null;
    final readyCount = fleet.members.where((m) => m.credentialsReady).length;
    final missingAccessCount = fleet.members.length - readyCount;

    final sections = <({String id, String label, IconData icon})>[
      (
        id: 'members',
        label: 'Roteadores / APs (${fleet.members.length})',
        icon: Icons.router_outlined,
      ),
      if (listSpec != null)
        (id: 'items', label: listSpec.title, icon: Icons.wifi),
      if (deviceAction != null)
        (id: 'device', label: deviceAction.title, icon: Icons.tune),
      if (hasTools)
        (id: 'tools', label: 'Ferramentas', icon: Icons.build_outlined),
    ];

    final activeSection = sections.any((s) => s.id == _section)
        ? _section
        : sections.first.id;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        SectionCard(
          title: fleetSpec?.title ?? plugin.name,
          subtitle: fleetSpec?.description ?? plugin.description,
          icon: plugin.wifi ? Icons.wifi_tethering : Icons.apps,
          iconTone: SemanticTone.plugin,
          trailing: SemanticChip(
            label: countNoun(fleet.members.length, 'roteador', 'roteadores'),
            tone: SemanticTone.plugin,
            compact: true,
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Wrap(
                spacing: 8,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  SemanticChip(
                    label: 'Plugin · ${plugin.slug}',
                    tone: SemanticTone.plugin,
                    icon: Icons.extension_outlined,
                    compact: true,
                  ),
                  if (missingAccessCount > 0)
                    SemanticChip(
                      label: countNoun(
                        missingAccessCount,
                        'AP sem acesso',
                        'APs sem acesso',
                      ),
                      tone: SemanticTone.warning,
                      icon: Icons.vpn_key_outlined,
                      compact: true,
                    ),
                  if (latestStatus?.finishedAt != null)
                    SemanticChip(
                      label:
                          'Lido ${formatRelativeTime(latestStatus!.finishedAt)}',
                      tone: SemanticTone.info,
                      compact: true,
                    ),
                ],
              ),
              if (isAdmin && widget.showAddAction ||
                  (isAdmin && statusAction != null && readyCount > 0) ||
                  router != null) ...<Widget>[
                const SizedBox(height: 12),
                SymmetricalActionBar(
                  children: <Widget>[
                    if (isAdmin && widget.showAddAction)
                      FilledButton.icon(
                        style: FilledButton.styleFrom(
                          backgroundColor: semantics.plugin,
                          foregroundColor: semantics.onPlugin,
                        ),
                        onPressed: () => _openAddRouter(fleet),
                        icon: const Icon(Icons.add, size: 18),
                        label: const Text(
                          'Adicionar roteador/AP',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                    if (isAdmin && statusAction != null && readyCount > 0)
                      OutlinedButton.icon(
                        style: OutlinedButton.styleFrom(
                          foregroundColor: semantics.plugin,
                          side: BorderSide(color: semantics.plugin),
                        ),
                        onPressed:
                            appsState.hasRunningBatch(
                              widget.pluginId,
                              statusAction,
                            )
                            ? null
                            : () => _runFleetOp(
                                () => refreshPluginFleetStatus(
                                  ref,
                                  widget.pluginId,
                                  fleet,
                                ),
                              ),
                        icon: const Icon(Icons.refresh, size: 18),
                        label: const Text(
                          'Atualizar redes',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                    if (router != null)
                      OutlinedButton.icon(
                        style: OutlinedButton.styleFrom(
                          foregroundColor: semantics.plugin,
                          side: BorderSide(color: semantics.plugin),
                        ),
                        onPressed: () => router.go('/apps/${widget.pluginId}'),
                        icon: const Icon(Icons.open_in_new, size: 17),
                        label: const Text(
                          'Abrir aplicativo',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                  ],
                ),
              ],
            ],
          ),
        ),
        if (sections.length > 1) ...<Widget>[
          const SizedBox(height: 12),
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: <Widget>[
                for (var i = 0; i < sections.length; i++) ...<Widget>[
                  if (i > 0) const SizedBox(width: 8),
                  ChoiceChip(
                    avatar: Icon(
                      sections[i].icon,
                      size: 16,
                      color: activeSection == sections[i].id
                          ? semantics.onPluginContainer
                          : semantics.plugin,
                    ),
                    label: Text(sections[i].label),
                    selected: activeSection == sections[i].id,
                    selectedColor: semantics.pluginContainer,
                    labelStyle: TextStyle(
                      fontWeight: FontWeight.w700,
                      color: activeSection == sections[i].id
                          ? semantics.onPluginContainer
                          : context.colorScheme.onSurface,
                    ),
                    side: BorderSide(
                      color: activeSection == sections[i].id
                          ? semantics.plugin
                          : context.colorScheme.outlineVariant,
                    ),
                    onSelected: (_) =>
                        setState(() => _section = sections[i].id),
                  ),
                ],
              ],
            ),
          ),
        ],
        const SizedBox(height: 12),
        switch (activeSection) {
          'items' when listSpec != null => PluginAppItemsTab(
            fleet: fleet,
            listSpec: listSpec,
            latestStatus: latestStatus,
            isAdmin: isAdmin,
            embedded: true,
          ),
          'device' => PluginAppDeviceActionTab(
            fleet: fleet,
            latestStatus: latestStatus,
            isAdmin: isAdmin,
            embedded: true,
          ),
          'tools' => PluginAppToolsTab(
            fleet: fleet,
            isAdmin: isAdmin,
            embedded: true,
          ),
          _ => PluginAppMembersTab(
            pluginId: widget.pluginId,
            fleet: fleet,
            appsState: appsState,
            isAdmin: isAdmin,
            runFleetOp: _runFleetOp,
            embedded: true,
            onFleetChanged: widget.onFleetChanged,
          ),
        },
      ],
    );
  }
}
