import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Renderização unificada dos chips de ferramentas detectadas em um host de
/// runner (ADR 034), com severidade consistente (`git` ausente -> `error`) e
/// tooltips de caminho preservados.
class RunnerToolsWrap extends StatelessWidget {
  const RunnerToolsWrap({
    super.key,
    required this.tools,
    this.spacing = 6,
    this.runSpacing = 6,
  });

  final List<RunnerToolStatus> tools;
  final double spacing;
  final double runSpacing;

  @override
  Widget build(BuildContext context) {
    if (tools.isEmpty) return const SizedBox.shrink();
    return Wrap(
      spacing: spacing,
      runSpacing: runSpacing,
      children: tools
          .map((tool) {
            final displayName = runnerToolDisplayName(tool.name);
            final isRequiredMissing =
                !tool.available && tool.name.trim().toLowerCase() == 'git';
            final tone = tool.available
                ? SemanticTone.success
                : (isRequiredMissing
                      ? SemanticTone.error
                      : SemanticTone.warning);
            final label = tool.available
                ? (tool.version != null
                      ? '$displayName ${tool.version}'
                      : displayName)
                : '$displayName · ausente';
            final tooltipMessage = tool.available
                ? (tool.path != null
                      ? '$displayName disponível em ${tool.path}'
                      : '$displayName disponível no servidor')
                : (isRequiredMissing
                      ? '$displayName não encontrado no PATH (obrigatório para o runner)'
                      : '$displayName não detectado no PATH do servidor');
            return Tooltip(
              message: tooltipMessage,
              child: SemanticChip(
                compact: true,
                tone: tone,
                icon: tool.available
                    ? runnerToolIcon(tool.name)
                    : (isRequiredMissing
                          ? Icons.error_outline
                          : Icons.warning_amber_outlined),
                label: label,
              ),
            );
          })
          .toList(growable: false),
    );
  }
}
