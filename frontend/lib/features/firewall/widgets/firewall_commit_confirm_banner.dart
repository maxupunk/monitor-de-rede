import 'package:flutter/scheduler.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Banner fixo de contagem regressiva de `commit-confirm` (ADR 036 §5 / UX §6.2).
///
/// Ancorado em `remainingSecs` recebido do servidor + `Ticker` monotônico local
/// (imune a clock skew entre servidor e navegador/celular, e ZERO `Timer.periodic`).
class FirewallCommitConfirmBanner extends StatefulWidget {
  const FirewallCommitConfirmBanner({
    super.key,
    required this.targetName,
    required this.pendingTx,
    required this.canManage,
    required this.busy,
    required this.onConfirm,
    required this.onRollback,
  });

  final String targetName;
  final FirewallPendingTx pendingTx;
  final bool canManage;
  final bool busy;
  final VoidCallback onConfirm;
  final VoidCallback onRollback;

  @override
  State<FirewallCommitConfirmBanner> createState() =>
      _FirewallCommitConfirmBannerState();
}

class _FirewallCommitConfirmBannerState
    extends State<FirewallCommitConfirmBanner>
    with SingleTickerProviderStateMixin {
  late final Ticker _ticker;
  int _initialTotalSecs = 60;
  int _anchorRemainingSecs = 60;
  Duration _anchorElapsed = Duration.zero;
  Duration _lastElapsed = Duration.zero;
  int _displayedSeconds = 60;

  @override
  void initState() {
    super.initState();
    _initialTotalSecs = _clampInitialTotal(widget.pendingTx.remainingSecs);
    _anchorRemainingSecs = widget.pendingTx.remainingSecs.clamp(0, 86400);
    _displayedSeconds = _anchorRemainingSecs;
    _ticker = createTicker(_onTick)..start();
  }

  @override
  void didUpdateWidget(covariant FirewallCommitConfirmBanner oldWidget) {
    super.didUpdateWidget(oldWidget);
    final changedTx =
        oldWidget.pendingTx.transactionId != widget.pendingTx.transactionId;
    final changedRemaining =
        oldWidget.pendingTx.remainingSecs != widget.pendingTx.remainingSecs ||
        oldWidget.pendingTx.serverNow != widget.pendingTx.serverNow;
    if (changedTx) {
      _initialTotalSecs = _clampInitialTotal(widget.pendingTx.remainingSecs);
      _reanchor(widget.pendingTx.remainingSecs);
    } else if (changedRemaining) {
      if (widget.pendingTx.remainingSecs > _initialTotalSecs) {
        _initialTotalSecs = widget.pendingTx.remainingSecs;
      }
      _reanchor(widget.pendingTx.remainingSecs);
    }
  }

  int _clampInitialTotal(int secs) => secs > 0 ? secs : 60;

  void _reanchor(int remainingSecs) {
    _anchorRemainingSecs = remainingSecs < 0 ? 0 : remainingSecs;
    _displayedSeconds = _anchorRemainingSecs;
    if (!_ticker.isActive && _anchorRemainingSecs > 0) {
      _anchorElapsed = Duration.zero;
      _lastElapsed = Duration.zero;
      _ticker.start();
    } else {
      _anchorElapsed = _lastElapsed;
    }
  }

  void _onTick(Duration elapsed) {
    if (!mounted) return;
    _lastElapsed = elapsed;
    final deltaSecs = (elapsed - _anchorElapsed).inSeconds;
    final nextSecs = (_anchorRemainingSecs - deltaSecs).clamp(
      0,
      _anchorRemainingSecs,
    );
    if (nextSecs != _displayedSeconds) {
      setState(() => _displayedSeconds = nextSecs);
    }
    if (nextSecs == 0 && _ticker.isActive) {
      _ticker.stop();
    }
  }

  @override
  void dispose() {
    _ticker.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final colors = context.semanticColors.resolve(SemanticTone.caution, scheme);
    final progress = _initialTotalSecs > 0
        ? (_displayedSeconds / _initialTotalSecs).clamp(0.0, 1.0)
        : 0.0;
    final prevVersion = widget.pendingTx.previousRevisionVersion;
    final prevLabel = prevVersion != null
        ? 'revisão v$prevVersion'
        : 'revisão anterior';

    return Semantics(
      liveRegion: true,
      label:
          'Alterações aplicadas em ${widget.targetName}. '
          'Reversão automática em $_displayedSeconds segundos.',
      child: NestedPanel(
        tone: SemanticTone.caution,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.timer_outlined, color: colors.onContainer, size: 22),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    _displayedSeconds > 0
                        ? 'Alterações aplicadas em ${widget.targetName} — confirme para manter (reversão automática em $_displayedSeconds s)'
                        : 'Prazo expirado em ${widget.targetName} — aguardando confirmação de rollback automático...',
                    style: context.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.w800,
                      color: colors.onContainer,
                    ),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 10),
            ClipRRect(
              borderRadius: BorderRadius.circular(6),
              child: LinearProgressIndicator(
                value: progress,
                minHeight: 7,
                backgroundColor: colors.onContainer.withValues(alpha: 0.16),
                valueColor: AlwaysStoppedAnimation<Color>(colors.foreground),
              ),
            ),
            const SizedBox(height: 8),
            Text(
              'Teste seu acesso agora. Se a conexão cair ou o tempo acabar, o '
              'equipamento volta sozinho para a $prevLabel sem depender da central.',
              style: context.textTheme.bodySmall?.copyWith(
                color: colors.onContainer,
              ),
            ),
            const SizedBox(height: 12),
            Wrap(
              alignment: WrapAlignment.end,
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                OutlinedButton.icon(
                  onPressed: (widget.canManage && !widget.busy)
                      ? widget.onRollback
                      : null,
                  style: OutlinedButton.styleFrom(
                    foregroundColor: context.semanticColors.error,
                    side: BorderSide(color: context.semanticColors.error),
                  ),
                  icon: const Icon(Icons.undo, size: 18),
                  label: const Text('Reverter agora'),
                ),
                FilledButton.icon(
                  onPressed: (widget.canManage && !widget.busy)
                      ? widget.onConfirm
                      : null,
                  style: FilledButton.styleFrom(
                    backgroundColor: context.semanticColors.success,
                    foregroundColor: context.semanticColors.onSuccess,
                  ),
                  icon: widget.busy
                      ? SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: context.semanticColors.onSuccess,
                          ),
                        )
                      : const Icon(Icons.check_circle_outline, size: 18),
                  label: const Text('Confirmar alterações'),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}
