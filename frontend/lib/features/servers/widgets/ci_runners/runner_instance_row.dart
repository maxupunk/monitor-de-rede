import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Linha de uma instância efêmera de runner (ativa no card ou histórica no diálogo).
class RunnerInstanceRow extends StatelessWidget {
  const RunnerInstanceRow({
    super.key,
    required this.runner,
    required this.canAdmin,
    this.stopping = false,
    this.onStop,
  });

  final RunnerView runner;
  final bool canAdmin;
  final bool stopping;
  final VoidCallback? onStop;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final meta = runnerInstanceStatusMeta(runner.status);
    final timestamp =
        runner.jobStartedAt ?? runner.startedAt ?? runner.finishedAt;

    return NestedPanel(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 6,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Wrap(
                spacing: 8,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  SemanticChip(
                    label: meta.label,
                    tone: meta.tone,
                    icon: meta.icon,
                    compact: true,
                  ),
                  Text(
                    runner.name,
                    style: context.textTheme.bodySmall?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ],
              ),
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  if (timestamp != null && timestamp.isNotEmpty)
                    Text(
                      formatRelativeTime(timestamp),
                      style: context.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  if (canAdmin && runner.isLive && onStop != null) ...<Widget>[
                    const SizedBox(width: 6),
                    IconButton(
                      tooltip: 'Parar runner',
                      visualDensity: VisualDensity.compact,
                      color: scheme.error,
                      onPressed: stopping ? null : onStop,
                      icon: stopping
                          ? const SizedBox(
                              width: 14,
                              height: 14,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.stop_circle_outlined, size: 18),
                    ),
                  ],
                ],
              ),
            ],
          ),
          if (runner.jobName != null &&
              runner.jobName!.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              runner.jobResult != null && runner.jobResult!.isNotEmpty
                  ? 'Job: ${runner.jobName} (${runner.jobResult})'
                  : 'Job: ${runner.jobName}',
              style: context.textTheme.bodySmall?.copyWith(
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
          if (runner.error != null &&
              runner.error!.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              runner.error!,
              style: context.textTheme.bodySmall?.copyWith(color: scheme.error),
            ),
          ],
        ],
      ),
    );
  }
}
