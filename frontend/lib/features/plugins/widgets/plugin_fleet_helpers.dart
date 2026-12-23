import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart'
    hide CredentialView;

export 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart'
    show pluginFleetStaleThreshold;

/// Executa uma operação de frota exibindo feedback padronizado e tratamento de
/// falha de autenticação no equipamento (DRY entre `PluginAppPage` e
/// `PluginFleetEmbeddedView`).
Future<void> runPluginFleetOp(
  BuildContext context,
  Future<void> Function() op, {
  String? successMessage,
}) async {
  try {
    await op();
    if (context.mounted && successMessage != null) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text(successMessage)));
    }
  } catch (err) {
    if (!context.mounted) return;
    if (isDeviceAuthFailure(err)) {
      await showDeviceAuthFailureDialog(context, err);
      return;
    }
    final msg = formatDeviceAccessError(err);
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
  }
}

/// Dispara leitura sob demanda do `statusAction` nos membros com acesso pronto,
/// ou recarrega a frota quando o plugin não declara `statusAction`.
Future<void> refreshPluginFleetStatus(
  WidgetRef ref,
  int pluginId,
  FleetView fleet,
) async {
  final statusAction = fleet.plugin.fleet?.statusAction;
  if (statusAction == null || statusAction.isEmpty) {
    await ref.read(pluginAppsProvider.notifier).loadFleet(pluginId);
    return;
  }
  final readyIds = fleet.members
      .where((m) => m.credentialsReady)
      .map((m) => m.deviceId)
      .toList(growable: false);
  if (readyIds.isEmpty) {
    throw const ApiException(
      message:
          'Nenhum equipamento com acesso: cadastre o acesso na aba Equipamentos.',
      statusCode: 400,
    );
  }
  await ref
      .read(pluginAppsProvider.notifier)
      .runAction(
        pluginId: pluginId,
        action: statusAction,
        deviceIds: readyIds,
        confirmWrite: false,
      );
}

/// Dispara uma única leitura automática quando a última leitura de status da
/// frota expirou (`pluginFleetStaleThreshold`), sem criar ciclos de polling nem
/// sobrepor lotes ainda em andamento.
bool maybeAutoReadPluginFleetStatus(
  WidgetRef ref,
  int pluginId,
  FleetView fleet, {
  DateTime? now,
}) {
  final isAdmin = ref.read(authProvider).canManagePlugins;
  final statusAction = fleet.plugin.fleet?.statusAction;
  if (!isAdmin || statusAction == null || statusAction.isEmpty) return false;
  final readyIds = fleet.members
      .where((m) => m.credentialsReady)
      .map((m) => m.deviceId)
      .toList(growable: false);
  if (readyIds.isEmpty) return false;

  final currentNow = now ?? ref.read(pluginAppsClockProvider)();
  final appsState = ref.read(pluginAppsProvider);
  final notifier = ref.read(pluginAppsProvider.notifier);
  if (notifier.hasAutoReadTriggered(pluginId, now: currentNow) ||
      appsState.hasRunningBatch(pluginId, statusAction)) {
    return false;
  }

  final latest = appsState.latestBatch(pluginId, statusAction);
  final finishedAt = parseDateOrNull(latest?.finishedAt);
  final isStale =
      finishedAt == null ||
      currentNow.difference(finishedAt) >= pluginFleetStaleThreshold;
  if (!isStale) return false;

  notifier.markAutoReadTriggered(pluginId, now: currentNow);
  notifier
      .runAction(
        pluginId: pluginId,
        action: statusAction,
        deviceIds: readyIds,
        confirmWrite: false,
      )
      .then<void>(
        (_) {},
        onError: (_) => notifier.clearAutoReadTriggered(pluginId),
      );
  return true;
}
