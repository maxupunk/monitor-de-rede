import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_action_flow.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre uma ação de frota pelo id que o manifesto cita (botão da lista, aba
/// Avançado, rádios de um equipamento): todas passam pelo mesmo fluxo
/// (formulário → revisar → aplicar). `false` quando nada abriu.
Future<bool> openFleetAction({
  required BuildContext context,
  required FleetView fleet,
  required String actionId,
  String? title,
  Map<String, dynamic> params = const <String, dynamic>{},
  List<int>? devices,
  bool direct = false,
  Map<String, dynamic>? summary,
  String? notice,
  Map<int, Map<String, dynamic>>? deviceParams,
}) async {
  final fleetAction = fleetActionOf(fleet.plugin, actionId);
  if (fleetAction == null ||
      deviceActionOf(fleet.plugin, fleetAction) == null) {
    _notify(
      context,
      'O plugin não traz a ação "$actionId". Atualize o plugin.',
    );
    return false;
  }
  if (fleet.members.isEmpty) {
    _notify(context, 'Adicione um equipamento ao aplicativo para começar.');
    return false;
  }
  if (!fleet.members.any((member) => member.credentialsReady)) {
    _notify(
      context,
      'Nenhum equipamento com acesso: cadastre o acesso na aba Equipamentos.',
    );
    return false;
  }
  // Só quem ainda está no aplicativo e tem acesso: os outros não aparecem na
  // lista do fluxo (não dariam para desmarcar) e falhariam na revisão.
  final ready = <int>{
    for (final member in fleet.members)
      if (member.credentialsReady) member.deviceId,
  };
  final preselected = devices?.where(ready.contains).toList(growable: false);
  if (preselected != null && preselected.isEmpty) {
    _notify(
      context,
      'Nenhum equipamento que tem este item está com acesso: cadastre o acesso na aba Equipamentos.',
    );
    return false;
  }
  await showFleetActionFlow(
    context: context,
    fleet: fleet,
    fleetAction: fleetAction,
    title: title,
    initialParams: params,
    preselectedDeviceIds: preselected,
    direct: direct,
    summary: summary,
    notice: notice,
    deviceParams: deviceParams,
  );
  return true;
}

/// Aplica a sugestão de um resultado (o plano de canais): pede confirmação e
/// roda a ação dela só nos equipamentos citados, cada um com os seus
/// parâmetros. Devolve o lote iniciado, ou `null` se o operador desistiu.
///
/// Lança o erro da API para quem chamou mostrar onde fizer sentido.
Future<int?> applyFleetFollowUp({
  required BuildContext context,
  required WidgetRef ref,
  required FleetView fleet,
  required FleetFollowUp followUp,
}) async {
  final target = fleetActionOf(fleet.plugin, followUp.action);
  final write = deviceActionOf(fleet.plugin, target)?.isWrite ?? false;
  final names = <int, String>{
    for (final member in fleet.members) member.deviceId: member.deviceName,
  };
  final notifier = ref.read(pluginAppsProvider.notifier);
  final confirmed = await showConfirmActionDialog(
    context: context,
    title: followUp.title,
    message: write
        ? 'Aplicar em ${followUp.devices.length} equipamento(s)? Isso altera a configuração deles; cada um guarda uma cópia e volta atrás se a conferência falhar.'
        : 'Rodar em ${followUp.devices.length} equipamento(s)?',
    details: Text(
      followUp.deviceIds.map((id) => names[id] ?? '#$id').join(', '),
    ),
    confirmLabel: 'Aplicar',
    tone: write ? SemanticTone.warning : SemanticTone.plugin,
    icon: Icons.done_all,
  );
  if (!confirmed) return null;
  return notifier.runAction(
    pluginId: fleet.plugin.id,
    action: followUp.action,
    deviceIds: followUp.deviceIds,
    confirmWrite: write,
    deviceParams: followUp.devices,
  );
}

void _notify(BuildContext context, String message) {
  ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(message)));
}
