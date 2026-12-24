import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Na linha da porta: por que ela não alerta, e como mudar isso.
class IgnoredInterfaceHint extends StatelessWidget {
  const IgnoredInterfaceHint({super.key, required this.onMonitor});

  /// `null` esconde a ação (sem permissão ou outra alteração em curso).
  final VoidCallback? onMonitor;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(bottom: 8),
    child: Wrap(
      spacing: 8,
      runSpacing: 4,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: <Widget>[
        Text(
          'Ligada no equipamento, sem acompanhamento aqui',
          style: context.textTheme.bodySmall?.copyWith(
            color: context.colorScheme.onSurface,
            fontWeight: FontWeight.w600,
          ),
        ),
        if (onMonitor != null)
          TextButton.icon(
            onPressed: onMonitor,
            icon: const Icon(Icons.visibility_outlined, size: 18),
            label: const Text('Acompanhar'),
          ),
      ],
    ),
  );
}

/// Com várias portas assim no equipamento, liga todas de uma vez.
class IgnoredInterfacesNotice extends ConsumerStatefulWidget {
  const IgnoredInterfacesNotice({
    super.key,
    required this.deviceId,
    required this.interfaces,
    required this.canWrite,
    required this.busy,
  });

  final int deviceId;
  final List<DeviceInterfaceModel> interfaces;
  final bool canWrite;
  final bool busy;

  @override
  ConsumerState<IgnoredInterfacesNotice> createState() =>
      _IgnoredInterfacesNoticeState();
}

class _IgnoredInterfacesNoticeState
    extends ConsumerState<IgnoredInterfacesNotice> {
  bool _saving = false;

  Future<void> _monitorAll(List<DeviceInterfaceModel> ignored) async {
    final notifier = ref.read(deviceDetailProvider.notifier);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Acompanhar ${ignored.length} portas?',
      message:
          'Elas passam a ter histórico de tráfego e a gerar alerta de queda: '
          '${ignored.map((iface) => iface.displayName).join(', ')}.',
      confirmLabel: 'Acompanhar',
      tone: SemanticTone.info,
      icon: Icons.visibility_outlined,
    );
    if (!confirmed || !mounted) return;
    setState(() => _saving = true);
    final error = await notifier.monitorInterfaces(
      widget.deviceId,
      ignored.map((iface) => iface.id).toList(growable: false),
    );
    if (!mounted) return;
    setState(() => _saving = false);
    if (error == null) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(error)));
  }

  @override
  Widget build(BuildContext context) {
    final ignored = widget.interfaces
        .where((iface) => iface.isIgnoredHere)
        .toList(growable: false);
    if (ignored.length < 2) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: NestedPanel(
        tone: SemanticTone.info,
        child: Wrap(
          spacing: 8,
          runSpacing: 6,
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            Text(
              '${ignored.length} portas ligadas no equipamento não são '
              'acompanhadas aqui e não geram alerta.',
            ),
            if (widget.canWrite)
              FilledButton.tonalIcon(
                onPressed: _saving || widget.busy
                    ? null
                    : () => _monitorAll(ignored),
                icon: const Icon(Icons.visibility_outlined, size: 18),
                label: Text(_saving ? 'Salvando...' : 'Acompanhar todas'),
              ),
          ],
        ),
      ),
    );
  }
}
