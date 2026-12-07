import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Painel reutilizável "Usar no workflow" com as duas variantes de `runs-on`
/// (direto no self-hosted e com fallback via variável `NETMONITOR_RUNNER_LABELS`).
class RunnerWorkflowSnippet extends StatelessWidget {
  const RunnerWorkflowSnippet({
    super.key,
    required this.workflowSnippet,
    required this.fallbackSnippet,
    required this.labels,
    this.title = 'Usar no workflow',
  });

  final String workflowSnippet;
  final String fallbackSnippet;
  final List<String> labels;
  final String title;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final effectiveFallback = fallbackSnippet.trim().isNotEmpty
        ? fallbackSnippet.trim()
        : kDefaultRunnerFallbackSnippet;
    final varValue = buildRunnerLabelsVariableValue(labels);

    return NestedPanel(
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(Icons.code, size: 17, color: scheme.primary),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  title,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 10),
          _SnippetBlock(
            label: 'Direto neste pool',
            code: workflowSnippet,
            copyLabel: 'Copiar direto',
            copiedMessage: 'Snippet direto copiado.',
          ),
          const SizedBox(height: 10),
          _SnippetBlock(
            label: 'Com fallback para ubuntu-latest (recomendado)',
            code: effectiveFallback,
            copyLabel: 'Copiar com fallback',
            copiedMessage: 'Snippet com fallback copiado.',
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Text(
                'Variável NETMONITOR_RUNNER_LABELS no repositório:',
                style: context.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
              SelectableText(
                varValue,
                style: context.textTheme.bodySmall?.copyWith(
                  fontFamily: 'monospace',
                  fontWeight: FontWeight.w700,
                ),
              ),
              TextButton.icon(
                onPressed: () => copyToClipboardWithFeedback(
                  context,
                  varValue,
                  message: 'Valor de NETMONITOR_RUNNER_LABELS copiado.',
                ),
                icon: const Icon(Icons.copy, size: 14),
                label: const Text('Copiar variável'),
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _SnippetBlock extends StatelessWidget {
  const _SnippetBlock({
    required this.label,
    required this.code,
    required this.copyLabel,
    required this.copiedMessage,
  });

  final String label;
  final String code;
  final String copyLabel;
  final String copiedMessage;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    return Container(
      decoration: BoxDecoration(
        color: scheme.surfaceContainerLowest,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: scheme.outlineVariant),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.fromLTRB(10, 6, 6, 4),
            child: Wrap(
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              spacing: 6,
              runSpacing: 4,
              children: <Widget>[
                Text(
                  label,
                  style: context.textTheme.labelMedium?.copyWith(
                    color: scheme.onSurfaceVariant,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                TextButton.icon(
                  onPressed: () => copyToClipboardWithFeedback(
                    context,
                    code,
                    message: copiedMessage,
                  ),
                  icon: const Icon(Icons.copy, size: 14),
                  label: Text(copyLabel),
                  style: TextButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                  ),
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
            child: SelectableText(
              code,
              style: TextStyle(
                fontFamily: 'monospace',
                fontSize: 12.5,
                color: scheme.onSurface,
              ),
            ),
          ),
        ],
      ),
    );
  }
}
