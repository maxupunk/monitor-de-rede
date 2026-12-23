import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/widgets/readiness_check_tile.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';
import 'package:url_launcher/url_launcher.dart';

/// Checklist ao vivo de prontidão (`POST /api/deploys/runners/github/readiness`)
/// com botões de ação contextuais por item (`copy`, `open_url`, `fork_approval`,
/// `refresh_connection`).
class RunnerReadinessPanel extends StatelessWidget {
  const RunnerReadinessPanel({
    super.key,
    required this.readiness,
    this.loading = false,
    this.busyActionKey,
    this.onRefresh,
    this.onEnableForkApproval,
    this.onRefreshConnection,
  });

  final RunnerReadinessView? readiness;
  final bool loading;
  final String? busyActionKey;
  final VoidCallback? onRefresh;
  final Future<void> Function()? onEnableForkApproval;
  final Future<void> Function()? onRefreshConnection;

  Future<void> _openUrl(BuildContext context, String rawUrl) async {
    final uri = Uri.tryParse(rawUrl);
    if (uri == null || (uri.scheme != 'https' && uri.scheme != 'http')) {
      return;
    }
    var opened = false;
    try {
      opened = await launchUrl(uri, mode: LaunchMode.externalApplication);
    } catch (_) {
      opened = false;
    }
    if (!opened && context.mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
          content: Text('Não foi possível abrir o link no navegador.'),
        ),
      );
    }
  }

  Future<void> _handleAction(
    BuildContext context,
    RunnerReadinessCheck check,
    RunnerReadinessAction action,
  ) async {
    switch (action.kind) {
      case 'copy':
        await copyToClipboardWithFeedback(
          context,
          action.value,
          message: 'Comando copiado para a área de transferência.',
        );
      case 'open_url':
        await _openUrl(context, action.value);
      case 'fork_approval':
        if (onEnableForkApproval != null) {
          await onEnableForkApproval!();
        }
      case 'refresh_connection':
        if (onRefreshConnection != null) {
          await onRefreshConnection!();
        }
    }
  }

  IconData _actionIcon(String kind) {
    return switch (kind) {
      'copy' => Icons.copy,
      'open_url' => Icons.open_in_new,
      'fork_approval' => Icons.shield_outlined,
      'refresh_connection' => Icons.refresh,
      _ => Icons.play_arrow_outlined,
    };
  }

  @override
  Widget build(BuildContext context) {
    if (loading && readiness == null) {
      return const NestedPanel(
        tone: SemanticTone.info,
        child: Row(
          children: <Widget>[
            SizedBox(
              width: 18,
              height: 18,
              child: CircularProgressIndicator(strokeWidth: 2),
            ),
            SizedBox(width: 12),
            Expanded(
              child: Text(
                'Conferindo servidor, permissões do GitHub e políticas de segurança…',
              ),
            ),
          ],
        ),
      );
    }

    final data = readiness;
    if (data == null) {
      // A conferência não terminou: sem ela não dá para criar o pool.
      if (onRefresh == null) return const SizedBox.shrink();
      return Align(
        alignment: Alignment.centerLeft,
        child: OutlinedButton.icon(
          onPressed: onRefresh,
          icon: const Icon(Icons.refresh, size: 16),
          label: const Text('Conferir novamente'),
        ),
      );
    }

    final summaryTone = data.hasErrors
        ? SemanticTone.error
        : (data.checks.any((c) => c.isWarning)
              ? SemanticTone.warning
              : SemanticTone.success);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Row(
          children: <Widget>[
            Expanded(
              child: SemanticChip(
                tone: summaryTone,
                compact: true,
                icon: data.hasErrors
                    ? Icons.error_outline
                    : (summaryTone == SemanticTone.warning
                          ? Icons.warning_amber_outlined
                          : Icons.check_circle_outline),
                label: data.hasErrors
                    ? 'Há pendências obrigatórias antes de criar'
                    : (summaryTone == SemanticTone.warning
                          ? 'Pronto com avisos'
                          : 'Tudo pronto para criar'),
              ),
            ),
            if (onRefresh != null) ...<Widget>[
              const SizedBox(width: 8),
              TextButton.icon(
                onPressed: loading ? null : onRefresh,
                icon: loading
                    ? const SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.refresh, size: 16),
                label: const Text('Conferir novamente'),
              ),
            ],
          ],
        ),
        const SizedBox(height: 10),
        for (final check in data.checks) ...<Widget>[
          ReadinessCheckTile(
            level: check.status,
            title: check.title,
            detail: check.detail,
            action: _actionButton(context, check),
          ),
          const SizedBox(height: 8),
        ],
      ],
    );
  }

  Widget? _actionButton(BuildContext context, RunnerReadinessCheck check) {
    final action = check.action;
    if (action == null || action.label.trim().isEmpty) return null;
    final busy = busyActionKey == check.key || loading;
    return FilledButton.tonalIcon(
      onPressed: busy ? null : () => _handleAction(context, check, action),
      icon: busy
          ? const SizedBox(
              width: 14,
              height: 14,
              child: CircularProgressIndicator(strokeWidth: 2),
            )
          : Icon(_actionIcon(action.kind), size: 16),
      label: Text(action.label),
    );
  }
}
