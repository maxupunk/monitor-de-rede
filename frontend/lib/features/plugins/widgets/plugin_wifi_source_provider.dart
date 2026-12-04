import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/mdi_icons.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_add_sheet.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_embedded_view.dart';

const String _pluginSourceIdPrefix = 'plugin:';

String wifiPluginSourceId(int pluginId) => '$_pluginSourceIdPrefix$pluginId';

int? parseWifiPluginSourceId(String sourceId) {
  if (!sourceId.startsWith(_pluginSourceIdPrefix)) return null;
  return int.tryParse(sourceId.substring(_pluginSourceIdPrefix.length));
}

bool _supportsWifiFleet(PluginSummary plugin) =>
    plugin.surfaces.contains('fleet') && plugin.fleet != null;

/// Converte o estado dos plugins e frotas no contrato neutro [WifiSourcesSnapshot].
///
/// Puramente declarativo: descobre qualquer plugin com `wifi == true` — ZERO
/// dependência de slug (funciona com OpenWrt, MikroTik, UniFi ou plugins custom).
WifiSourcesSnapshot buildWifiSourcesSnapshotFromPlugins(
  PluginsState pluginsState,
  PluginAppsState appsState,
) {
  final summariesById = <int, PluginSummary>{};
  for (final fleet in appsState.fleets.values) {
    if (fleet.plugin.wifi) {
      summariesById[fleet.plugin.id] = fleet.plugin;
    }
  }
  for (final plugin in pluginsState.library) {
    if (plugin.wifi) {
      summariesById[plugin.id] = plugin;
    }
  }

  final appsById = <int, PluginApp>{
    for (final app in appsState.apps) app.id: app,
  };

  final sources = summariesById.values.map((plugin) {
    final fleet = appsState.fleets[plugin.id];
    final app = appsById[plugin.id];
    final supportsFleet = _supportsWifiFleet(plugin);
    final fleetTitle = plugin.fleet?.title?.trim();
    final name = (fleetTitle != null && fleetTitle.isNotEmpty)
        ? fleetTitle
        : plugin.name;
    final memberCount = fleet != null
        ? fleet.members.length
        : (app?.members ?? 0);
    final readyCount = fleet != null
        ? fleet.members.where((m) => m.credentialsReady).length
        : 0;
    final missingAccessCount = fleet != null
        ? fleet.members.where((m) => !m.credentialsReady).length
        : 0;

    final candidateCount = fleet != null
        ? fleet.candidates.where((c) => !c.isIncompatible).length
        : 0;

    return WifiSourceInfo(
      id: wifiPluginSourceId(plugin.id),
      name: name,
      status: plugin.status,
      description: plugin.fleet?.description ?? plugin.description,
      icon: iconFromMdiName(
        plugin.fleet?.icon ?? app?.icon,
        fallback: Icons.wifi_tethering,
      ),
      supportsFleet: supportsFleet,
      memberCount: memberCount,
      readyMemberCount: readyCount,
      missingAccessMemberCount: missingAccessCount,
      candidateCount: candidateCount,
      fleetLoaded: fleet != null,
      appRoute: supportsFleet ? '/apps/${plugin.id}' : null,
      canEnableDirectly:
          plugin.status == 'disabled' && plugin.source == 'builtin',
      canPromoteDirectly: plugin.status == 'tested',
    );
  }).toList();

  sources.sort((a, b) {
    int rank(WifiSourceInfo s) {
      if (s.isActive && s.supportsFleet) return 0;
      if (s.isActive) return 1;
      if (s.canActivateInline) return 2;
      return 3;
    }

    final cmp = rank(a).compareTo(rank(b));
    if (cmp != 0) return cmp;
    return a.name.toLowerCase().compareTo(b.name.toLowerCase());
  });

  return WifiSourcesSnapshot(
    sources: List<WifiSourceInfo>.unmodifiable(sources),
    loading: pluginsState.libraryLoading || appsState.loading,
    error: pluginsState.libraryError,
  );
}

Future<void> _ensurePluginWifiSourcesLoaded(
  WidgetRef ref, {
  bool force = false,
}) async {
  final pluginsNotifier = ref.read(pluginsProvider.notifier);
  final appsNotifier = ref.read(pluginAppsProvider.notifier);
  final shouldFetchLibrary = force || ref.read(pluginsProvider).library.isEmpty;
  final shouldFetchApps = force || ref.read(pluginAppsProvider).apps.isEmpty;
  try {
    if (shouldFetchLibrary) {
      await pluginsNotifier.fetchLibrary();
    }
    if (shouldFetchApps) {
      await appsNotifier.fetchApps();
    }
    if (!ref.context.mounted) return;
    final refreshedPlugins = ref.read(pluginsProvider).library;
    final loadedFleets = ref.read(pluginAppsProvider).fleets;
    final activeFleetIds = refreshedPlugins
        .where((p) => p.wifi && p.status == 'active' && _supportsWifiFleet(p))
        .map((p) => p.id)
        .toList(growable: false);
    for (final pluginId in activeFleetIds) {
      if (force || !loadedFleets.containsKey(pluginId)) {
        await appsNotifier.loadFleet(pluginId);
      }
    }
  } catch (_) {
    // Erros ficam expostos no state dos providers sem derrubar a tela.
  }
}

Future<bool> _activatePluginWifiSource(
  BuildContext context,
  WidgetRef ref,
  WifiSourceInfo source,
) async {
  final pluginId = parseWifiPluginSourceId(source.id);
  if (pluginId == null) return false;
  final step = source.canPromoteDirectly
      ? 'promote'
      : source.canEnableDirectly
      ? 'enable'
      : null;
  final router = GoRouter.maybeOf(context);
  if (step == null) {
    router?.go('/plugins');
    return false;
  }
  final pluginsNotifier = ref.read(pluginsProvider.notifier);
  final appsNotifier = ref.read(pluginAppsProvider.notifier);
  final messenger = ScaffoldMessenger.maybeOf(context);
  try {
    final detail = await pluginsNotifier.lifecycle(pluginId, step);
    if (detail.summary.status == 'active' &&
        _supportsWifiFleet(detail.summary)) {
      await appsNotifier.loadFleet(pluginId);
    }
    if (detail.summary.status == 'active') {
      if (messenger != null && messenger.mounted) {
        messenger.showSnackBar(
          SnackBar(content: Text('Provedor "${source.name}" ativado.')),
        );
      }
      return true;
    }
    if (context.mounted) {
      router?.go('/plugins');
    }
    return false;
  } catch (err) {
    if (messenger != null && messenger.mounted) {
      messenger.showSnackBar(SnackBar(content: Text(describeError(err))));
    }
    return false;
  }
}

Future<bool> _openPluginAddRouterSheet(
  BuildContext context,
  WidgetRef ref,
  WifiSourceInfo source,
) async {
  final pluginId = parseWifiPluginSourceId(source.id);
  if (pluginId == null) return false;
  final appsNotifier = ref.read(pluginAppsProvider.notifier);
  if (ref.read(pluginAppsProvider).fleets[pluginId] == null) {
    await appsNotifier.loadFleet(pluginId);
  }
  if (!context.mounted) return false;
  return showPluginFleetAddSheet(
    context: context,
    pluginId: pluginId,
    title: 'Adicionar roteador/AP · ${source.name}',
    subtitle:
        'Detecte o sistema operacional ou vincule equipamentos compatíveis à Central Wi-Fi.',
  );
}

/// Provedor de fontes Wi-Fi baseado em plugins declarativos (`wifi: true`),
/// registrado na área Rede via `vpnArea.wifiSourceProviders` (ADR 017).
final WifiSourceProviderContribution pluginWifiSourceProvider =
    WifiSourceProviderContribution(
      id: 'device-plugins-wifi',
      area: ProductArea.network,
      order: 10,
      watchSources: (ref) => buildWifiSourcesSnapshotFromPlugins(
        ref.watch(pluginsProvider),
        ref.watch(pluginAppsProvider),
      ),
      ensureLoaded: _ensurePluginWifiSourcesLoaded,
      activateSource: _activatePluginWifiSource,
      openAddRouterSheet: _openPluginAddRouterSheet,
      managementBuilder: (_, _, source, {onFleetChanged}) {
        final pluginId = parseWifiPluginSourceId(source.id);
        if (pluginId == null) return const SizedBox.shrink();
        return PluginFleetEmbeddedView(
          pluginId: pluginId,
          showAddAction: false,
          onFleetChanged: onFleetChanged,
        );
      },
    );
