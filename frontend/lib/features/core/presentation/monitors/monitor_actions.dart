import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Ações do monitor com o retorno para quem clicou, iguais na lista e no
/// detalhe.

/// Status do monitor como a tela o chama.
String monitorStatusLabel(String normalizedStatus) =>
    switch (normalizedStatus) {
      'up' => 'Online',
      'warning' => 'Atenção',
      'down' => 'Fora do ar',
      'disabled' => 'Desativado',
      _ => 'Sem leitura',
    };

/// Status do monitor com o mesmo rótulo do filtro e dos indicadores.
class MonitorStatusBadge extends StatelessWidget {
  const MonitorStatusBadge({
    super.key,
    required this.monitor,
    this.compact = false,
  });

  final MonitorModel monitor;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final status = monitor.normalizedStatus;
    return StatusIndicator(
      label: monitorStatusLabel(status),
      tone: switch (status) {
        'up' => SemanticTone.success,
        'warning' => SemanticTone.warning,
        'down' => SemanticTone.error,
        'disabled' => SemanticTone.secondary,
        _ => SemanticTone.info,
      },
      compact: compact,
    );
  }
}

void _notify(ScaffoldMessengerState messenger, String message) =>
    messenger.showSnackBar(SnackBar(content: Text(message)));

String _failure(WidgetRef ref, String fallback) =>
    ref.read(monitorsProvider).error ?? fallback;

Future<void> runMonitorWithFeedback(
  BuildContext context,
  WidgetRef ref,
  MonitorModel monitor,
) async {
  final messenger = ScaffoldMessenger.of(context);
  final run = await ref.read(monitorsProvider.notifier).runMonitor(monitor.id);
  if (!context.mounted) return;
  if (!run.ok) {
    _notify(messenger, _failure(ref, 'Não foi possível verificar agora.'));
    return;
  }
  if (run.pending) {
    _notify(
      messenger,
      'Verificação de ${monitor.name} enviada ao agente. O resultado aparece '
      'aqui assim que ele responder.',
    );
    return;
  }
  final state = ref.read(monitorsProvider);
  final current = state.currentMonitor?.id == monitor.id
      ? state.currentMonitor
      : state.monitors.where((m) => m.id == monitor.id).firstOrNull;
  final status = monitorStatusLabel((current ?? monitor).normalizedStatus);
  _notify(messenger, 'Verificação concluída: ${monitor.name} · $status.');
}

Future<void> toggleMonitorWithFeedback(
  BuildContext context,
  WidgetRef ref,
  MonitorModel monitor,
) async {
  final messenger = ScaffoldMessenger.of(context);
  final enable = !monitor.isEnabled;
  final ok = await ref
      .read(monitorsProvider.notifier)
      .toggleEnabled(monitor.id, enable);
  if (!context.mounted) return;
  _notify(
    messenger,
    !ok
        ? _failure(ref, 'Não foi possível alterar o monitor.')
        : enable
        ? '"${monitor.name}" voltou a ser verificado.'
        : '"${monitor.name}" pausado: não verifica nem avisa até ser reativado.',
  );
}

/// Pede a confirmação e exclui. `true` quando o monitor saiu.
Future<bool> deleteMonitorWithFeedback(
  BuildContext context,
  WidgetRef ref,
  MonitorModel monitor,
) async {
  final messenger = ScaffoldMessenger.of(context);
  final confirmed = await showConfirmActionDialog(
    context: context,
    title: 'Excluir monitor?',
    message:
        'O monitor "${monitor.name}", o histórico de verificações e os alertas '
        'dele serão apagados. Para só parar de verificar, pause o monitor.',
    confirmLabel: 'Excluir',
  );
  if (!confirmed || !context.mounted) return false;
  final ok = await ref
      .read(monitorsProvider.notifier)
      .deleteMonitor(monitor.id);
  if (!context.mounted) return ok;
  _notify(
    messenger,
    ok
        ? 'Monitor "${monitor.name}" excluído.'
        : _failure(ref, 'Não foi possível excluir o monitor.'),
  );
  return ok;
}
