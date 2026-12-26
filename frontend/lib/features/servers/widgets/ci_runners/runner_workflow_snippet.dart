import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Painel reutilizável "Como usar no workflow" com destaque em 1 linha limpa
/// (`runs-on: [self-hosted, netmonitor]` ou `[self-hosted, windows, netmonitor]`)
/// copiável em 1 clique e nota discreta dos rótulos completos do pool.
class RunnerWorkflowSnippet extends StatelessWidget {
  const RunnerWorkflowSnippet({
    super.key,
    required this.labels,
    this.recommendedRunsOn = '',
    this.runtime = 'docker',
    this.title = 'Como usar no workflow',
    this.subtitle,
  });

  final List<String> labels;
  final String recommendedRunsOn;
  final String runtime;
  final String title;
  final String? subtitle;

  bool get _isNative => runtime.trim().toLowerCase() == 'native';

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final defaultRunsOn = _isNative
        ? kRecommendedWindowsRunnerRunsOn
        : kRecommendedRunnerRunsOn;
    final effectiveRunsOn = recommendedRunsOn.trim().isNotEmpty
        ? recommendedRunsOn.trim()
        : defaultRunsOn;
    final effectiveLabels =
        labels.contains('self-hosted') &&
            (!_isNative || labels.any((l) => l.toLowerCase() == 'windows'))
        ? labels
        : effectiveRunnerLabels(labels, native: _isNative);
    final effectiveSubtitle =
        subtitle ??
        (_isNative
            ? 'Substitua windows-latest pela linha abaixo nos jobs Windows do seu workflow:'
            : 'Substitua ubuntu-latest pela linha abaixo nos jobs Linux do seu workflow:');

    return NestedPanel(
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(Icons.code, size: 18, color: scheme.primary),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  title,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
              ),
            ],
          ),
          if (effectiveSubtitle.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              effectiveSubtitle,
              style: context.textTheme.bodySmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
          ],
          const SizedBox(height: 10),
          Container(
            decoration: BoxDecoration(
              color: scheme.surfaceContainerLowest,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: scheme.primary.withValues(alpha: 0.45)),
            ),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Wrap(
                alignment: WrapAlignment.spaceBetween,
                crossAxisAlignment: WrapCrossAlignment.center,
                spacing: 8,
                runSpacing: 6,
                children: <Widget>[
                  SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    child: SelectableText(
                      effectiveRunsOn,
                      style: TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 13,
                        fontWeight: FontWeight.w700,
                        color: scheme.onSurface,
                      ),
                    ),
                  ),
                  FilledButton.tonalIcon(
                    onPressed: () => copyToClipboardWithFeedback(
                      context,
                      effectiveRunsOn,
                      message: 'Linha runs-on copiada.',
                    ),
                    icon: const Icon(Icons.copy, size: 15),
                    label: const Text('Copiar'),
                    style: FilledButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 6,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
          if (effectiveLabels.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Wrap(
              spacing: 6,
              runSpacing: 4,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Text(
                  'Rótulos completos deste pool:',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
                for (final label in effectiveLabels)
                  SemanticChip(
                    compact: true,
                    tone: label.toLowerCase() == 'windows'
                        ? SemanticTone.info
                        : SemanticTone.secondary,
                    label: label,
                  ),
              ],
            ),
          ],
          if (_isNative) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.info,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Icon(
                    Icons.lightbulb_outline,
                    size: 16,
                    color: context.semanticColors
                        .resolve(SemanticTone.info, scheme)
                        .foreground,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      'Dica para builds Flutter Windows (flutter build windows): '
                      'mantenha Flutter, CMake e Visual Studio Build Tools (MSVC) '
                      'no PATH do servidor Windows. A pasta _work é limpa a cada job, '
                      'enquanto PUB_CACHE e RUNNER_TOOL_CACHE podem ser reutilizados '
                      'com o cache de ferramentas ativado.',
                      style: context.textTheme.bodySmall,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }
}
