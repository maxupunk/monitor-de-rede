import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O motivo da falha de leitura de um AP e quando foi a tentativa.
String wifiReadFailureText(WifiDeviceSnapshotModel snapshot) {
  final when = snapshot.readAt == null
      ? ''
      : ' · tentativa ${formatRelativeTime(snapshot.readAt)}';
  return '${snapshot.deviceName}: '
      '${snapshot.error ?? 'a leitura falhou.'}$when';
}

/// O que impede a Central de mostrar tudo: o pedido de leitura que falhou e os
/// APs que não responderam — os aparelhos deles não aparecem na lista, e sem
/// este aviso pareceriam desconectados.
class WifiReadProblemsPanel extends ConsumerWidget {
  const WifiReadProblemsPanel({super.key, this.summaryOnly = false});

  /// Só a contagem, para telas em que o mapa precisa da altura.
  final bool summaryOnly;

  static const int _shown = 3;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final wifi = ref.watch(wifiClientsProvider);
    final canWrite = ref.watch(authProvider).canWrite;
    final failed = wifi.failedDevices;
    final error = wifi.error;
    if (error == null && failed.isEmpty) return const SizedBox.shrink();
    void retry() => ref.read(wifiClientsProvider.notifier).refresh();

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (error != null) ...<Widget>[
          const SizedBox(height: 8),
          canWrite
              ? InlineErrorPanel(message: error, onRetry: retry)
              : NestedPanel(tone: SemanticTone.error, child: Text(error)),
        ],
        if (failed.isNotEmpty) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  '${countNoun(failed.length, 'AP não respondeu', 'APs não responderam')}. '
                  'Os aparelhos conectados neles não aparecem aqui.',
                  style: context.textTheme.bodyMedium?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                if (!summaryOnly) ...<Widget>[
                  for (final snapshot in failed.take(_shown))
                    Text(
                      wifiReadFailureText(snapshot),
                      style: context.textTheme.bodySmall,
                    ),
                  if (failed.length > _shown)
                    Text(
                      'e mais ${failed.length - _shown}.',
                      style: context.textTheme.bodySmall,
                    ),
                ],
              ],
            ),
          ),
        ],
      ],
    );
  }
}
