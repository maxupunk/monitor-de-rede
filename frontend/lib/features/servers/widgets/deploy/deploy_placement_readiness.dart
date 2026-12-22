import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/inline_error_panel.dart';
import 'package:netmonitor_app/features/servers/widgets/readiness_check_tile.dart';

/// A conferência do servidor + projeto escolhidos, no assistente e na edição
/// do alvo: só vale a última pedida e trocar a escolha apaga a anterior.
mixin DeployPlacementReadiness<T extends ConsumerStatefulWidget>
    on ConsumerState<T> {
  DeployReadinessView? _readiness;
  String? _readinessError;
  bool _checkingReadiness = false;
  int _readinessSeq = 0;

  void clearReadiness() {
    _readinessSeq++;
    setState(() {
      _readiness = null;
      _readinessError = null;
      _checkingReadiness = false;
    });
  }

  /// [targetId] confere o alvo como está gravado, sem acusá-lo de conflito
  /// com ele mesmo.
  Future<void> checkReadiness({
    required int? probeId,
    required String project,
    int? targetId,
  }) async {
    clearReadiness();
    if (probeId == null || project.trim().isEmpty) return;
    final seq = _readinessSeq;
    setState(() => _checkingReadiness = true);
    try {
      final notifier = ref.read(deploysProvider.notifier);
      final view = targetId == null
          ? await notifier.readinessFor(probeId, project.trim())
          : await notifier.targetReadiness(targetId);
      if (!mounted || seq != _readinessSeq) return;
      setState(() {
        _readiness = view;
        _checkingReadiness = false;
      });
    } catch (err) {
      if (!mounted || seq != _readinessSeq) return;
      setState(() {
        _readinessError = describeError(
          err,
          fallback: 'Não foi possível conferir o servidor.',
        );
        _checkingReadiness = false;
      });
    }
  }

  Widget buildReadiness({required VoidCallback onRetry}) {
    if (_checkingReadiness) {
      return const Padding(
        padding: EdgeInsets.only(top: 12),
        child: Row(
          children: <Widget>[
            SizedBox.square(
              dimension: 16,
              child: CircularProgressIndicator(strokeWidth: 2),
            ),
            SizedBox(width: 10),
            Expanded(child: Text('Conferindo o servidor…')),
          ],
        ),
      );
    }
    final error = _readinessError;
    if (error != null) {
      return Padding(
        padding: const EdgeInsets.only(top: 12),
        child: InlineErrorPanel(message: error, onRetry: onRetry),
      );
    }
    final checks = _readiness?.checks ?? const <DeployReadinessCheck>[];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final check in checks)
          Padding(
            padding: const EdgeInsets.only(top: 8),
            child: ReadinessCheckTile(
              level: check.level,
              title: check.title,
              detail: check.detail,
              fix: check.fix,
            ),
          ),
      ],
    );
  }
}
