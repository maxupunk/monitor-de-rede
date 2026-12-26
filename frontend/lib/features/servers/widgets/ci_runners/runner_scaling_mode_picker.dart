import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Seletor reutilizável do modo de escala do pool de runners (`on_demand` vs `fixed`),
/// adaptando descrições e badges conforme o runtime (`native` Windows vs `docker` Linux).
class RunnerScalingModePicker extends StatelessWidget {
  const RunnerScalingModePicker({
    super.key,
    required this.scalingMode,
    required this.isNative,
    required this.onChanged,
  });

  final String scalingMode;
  final bool isNative;
  final ValueChanged<String> onChanged;

  @override
  Widget build(BuildContext context) {
    final isOnDemand = scalingMode == 'on_demand';
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          'Modo de escala',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Sob demanda',
          subtitle: isNative
              ? 'Escala a partir de 0 via webhook workflow_job. Uma única VM '
                    'Windows atende vários repositórios privados em fila justa '
                    'sem runners ociosos.'
              : 'Escala a partir de 0 via webhook workflow_job sem manter '
                    'containers ociosos.',
          icon: Icons.bolt_outlined,
          tone: SemanticTone.success,
          badge: isNative ? 'Recomendado para Windows' : null,
          badgeTone: SemanticTone.success,
          selected: isOnDemand,
          onTap: () => onChanged('on_demand'),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Fixo (Sempre pronto)',
          subtitle: isNative
              ? 'Mantém N runners conectados esperando jobs. Ideal se a '
                    'central não recebe webhook público do GitHub.'
              : 'Mantém N containers conectados esperando jobs. Ideal se a '
                    'central não recebe webhook público do GitHub.',
          icon: Icons.layers_outlined,
          tone: SemanticTone.primary,
          badge: !isNative ? 'Padrão para Docker' : null,
          badgeTone: SemanticTone.primary,
          selected: !isOnDemand,
          onTap: () => onChanged('fixed'),
        ),
      ],
    );
  }
}
