import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// Confirma a exclusão dizendo tudo o que vai junto, exclui e avisa o
/// resultado. Devolve `true` só quando o dispositivo foi mesmo removido.
Future<bool> confirmAndDeleteDevice(
  BuildContext context,
  WidgetRef ref,
  DeviceModel device,
) async {
  final children = ref
      .read(devicesProvider)
      .items
      .where((d) => d.parentId == device.id)
      .length;
  final confirmed = await showConfirmActionDialog(
    context: context,
    title: 'Excluir dispositivo',
    message:
        'Excluir "${device.name}" apaga também os monitores, o histórico de '
        'métricas e eventos, as regras de alerta e os enlaces dele na '
        'topologia. Esta ação não pode ser desfeita.',
    details: children == 0
        ? null
        : Text(
            '${countNoun(children, 'dispositivo ligado', 'dispositivos ligados')} '
            'a ele ${children == 1 ? 'continua cadastrado' : 'continuam cadastrados'}, '
            'mas sem dispositivo pai.',
          ),
    confirmLabel: 'Excluir',
  );
  if (!confirmed || !context.mounted) return false;
  final messenger = ScaffoldMessenger.of(context);
  final deleted = await ref
      .read(devicesProvider.notifier)
      .deleteDevice(device.id);
  if (!context.mounted) return deleted;
  messenger.showSnackBar(
    SnackBar(
      content: Text(
        deleted
            ? '"${device.name}" removido.'
            : 'Não foi possível excluir "${device.name}". '
                  '${ref.read(devicesProvider).error ?? 'Tente de novo.'}',
      ),
    ),
  );
  return deleted;
}
