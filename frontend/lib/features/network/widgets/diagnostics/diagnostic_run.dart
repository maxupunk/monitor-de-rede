import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Execução de um diagnóstico com resultado aos poucos: distingue o fim normal,
/// a parada pedida pelo operador e a conexão que caiu no meio.
mixin DiagnosticRun<T extends ConsumerStatefulWidget> on ConsumerState<T> {
  bool running = false;
  String? runError;

  /// O operador parou: o que está na tela é só uma parte.
  bool stopped = false;
  VoidCallback? _cancel;

  // ignore: use_setters_to_change_properties
  void onCancelAvailable(VoidCallback cancel) => _cancel = cancel;

  void stopRun() {
    stopped = true;
    _cancel?.call();
  }

  void clearRun() {
    runError = null;
    stopped = false;
  }

  /// Roda [body], que devolve `true` quando o servidor avisou que terminou.
  Future<void> guardRun(Future<bool> Function() body) async {
    setState(() {
      clearRun();
      running = true;
    });
    try {
      final finished = await body();
      if (mounted && !finished && !stopped && runError == null) {
        setState(
          () => runError =
              'A conexão terminou antes do fim. O resultado abaixo é parcial.',
        );
      }
    } catch (err) {
      if (mounted && !stopped) setState(() => runError = describeError(err));
    } finally {
      _cancel = null;
      if (mounted) setState(() => running = false);
    }
  }

  /// Lê os eventos até [finalType]; `error` do servidor também encerra.
  Future<bool> readEvents(
    Stream<Map<String, dynamic>> stream, {
    required String finalType,
    required void Function(String type, Map<String, dynamic> event) onEvent,
  }) async {
    var finished = false;
    await for (final event in stream) {
      if (!mounted) break;
      final type = (event['type'] as String?) ?? '';
      if (type == 'error') {
        finished = true;
        setState(
          () => runError =
              (event['message'] as String?) ??
              'O servidor não conseguiu concluir o diagnóstico.',
        );
      } else {
        setState(() => onEvent(type, event));
      }
      if (type == finalType) finished = true;
    }
    return finished;
  }

  @override
  void dispose() {
    _cancel?.call();
    super.dispose();
  }

  List<Widget> runNotices() => <Widget>[
    if (runError != null) ...<Widget>[
      const SizedBox(height: 12),
      NestedPanel(tone: SemanticTone.error, child: Text(runError!)),
    ],
    if (stopped && !running) ...<Widget>[
      const SizedBox(height: 12),
      const NestedPanel(
        tone: SemanticTone.warning,
        child: Text('Interrompido por você. O resultado é parcial.'),
      ),
    ],
  ];
}

class CopyResultButton extends StatelessWidget {
  const CopyResultButton({super.key, required this.text});

  /// Montado só no toque: o resultado muda a cada evento.
  final String Function() text;

  @override
  Widget build(BuildContext context) {
    return Align(
      alignment: Alignment.centerRight,
      child: OutlinedButton.icon(
        onPressed: () => copyToClipboardWithFeedback(
          context,
          text(),
          message: 'Resultado copiado.',
        ),
        icon: const Icon(Icons.copy, size: 18),
        label: const Text('Copiar resultado'),
      ),
    );
  }
}
