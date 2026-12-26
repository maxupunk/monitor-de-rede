import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_labels_editor.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_scaling_mode_picker.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Passo 3 do assistente de pool: modo de escala, nome, rótulos, capacidade
/// simultânea, limites de CPU/memória e cache de ferramentas.
class RunnerPoolWizardCapacityStep extends StatelessWidget {
  const RunnerPoolWizardCapacityStep({
    super.key,
    required this.host,
    required this.isNative,
    required this.isPublic,
    required this.scalingMode,
    required this.desiredRunners,
    required this.customLabels,
    required this.toolCache,
    required this.nameController,
    required this.cpusController,
    required this.memoryController,
    required this.cpuValidator,
    required this.memoryValidator,
    this.onAdjustHostLimits,
    required this.onScalingModeChanged,
    required this.onNameChanged,
    required this.onLabelsChanged,
    required this.onDesiredChanged,
    required this.onResourcesChanged,
    required this.onToolCacheChanged,
  });

  final RunnerHostView host;
  final bool isNative;
  final bool isPublic;
  final String scalingMode;
  final int desiredRunners;
  final List<String> customLabels;
  final bool toolCache;
  final TextEditingController nameController;
  final TextEditingController cpusController;
  final TextEditingController memoryController;
  final FormFieldValidator<String> cpuValidator;
  final FormFieldValidator<String> memoryValidator;
  final VoidCallback? onAdjustHostLimits;
  final ValueChanged<String> onScalingModeChanged;
  final ValueChanged<String> onNameChanged;
  final ValueChanged<List<String>> onLabelsChanged;
  final ValueChanged<int> onDesiredChanged;
  final VoidCallback onResourcesChanged;
  final ValueChanged<bool> onToolCacheChanged;

  @override
  Widget build(BuildContext context) {
    final isOnDemand = scalingMode == 'on_demand';
    final hostMax = host.maxRunners > 0 ? host.maxRunners : 1;
    final desired = desiredRunners.clamp(1, hostMax);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        NestedPanel(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
          child: Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              Text(
                'Limite do servidor: ${countNoun(host.maxRunners, 'runner')} · ${formatRunnerHostResourceSummary(host.cpus, host.memory)}',
                style: context.textTheme.bodySmall?.copyWith(
                  fontWeight: FontWeight.w600,
                ),
              ),
              if (onAdjustHostLimits != null)
                OutlinedButton.icon(
                  onPressed: onAdjustHostLimits,
                  icon: const Icon(Icons.tune, size: 16),
                  label: const Text('Ajustar limites'),
                ),
            ],
          ),
        ),
        if (host.maxRunners <= 0) ...<Widget>[
          const SizedBox(height: 10),
          const NestedPanel(
            tone: SemanticTone.warning,
            padding: EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            child: Text(
              'O limite de runners deste servidor está zerado (0). Aumente o '
              'limite em "Ajustar limites" para continuar.',
            ),
          ),
        ],
        const SizedBox(height: 12),
        RunnerScalingModePicker(
          scalingMode: scalingMode,
          isNative: isNative,
          onChanged: onScalingModeChanged,
        ),
        const SizedBox(height: 12),
        TextField(
          controller: nameController,
          decoration: const InputDecoration(
            labelText: 'Nome do pool',
            hintText: 'monitor-de-rede-central',
          ),
          onChanged: onNameChanged,
        ),
        const SizedBox(height: 12),
        RunnerLabelsEditor(
          labels: customLabels,
          isNative: isNative,
          onChanged: onLabelsChanged,
        ),
        const SizedBox(height: 12),
        Row(
          children: <Widget>[
            Flexible(
              child: Text(
                isOnDemand
                    ? 'Máximo de builds simultâneos:'
                    : 'Runners sempre prontos:',
                style: context.textTheme.labelLarge?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
            const SizedBox(width: 8),
            IconButton(
              tooltip: 'Diminuir',
              onPressed: desired > 1
                  ? () => onDesiredChanged(desired - 1)
                  : null,
              icon: const Icon(Icons.remove_circle_outline),
            ),
            Text(
              '$desired',
              style: context.textTheme.titleMedium?.copyWith(
                fontWeight: FontWeight.w800,
              ),
            ),
            IconButton(
              tooltip: 'Aumentar',
              onPressed: host.maxRunners > 0 && desired < hostMax
                  ? () => onDesiredChanged(desired + 1)
                  : null,
              icon: const Icon(Icons.add_circle_outline),
            ),
          ],
        ),
        if (isOnDemand) ...<Widget>[
          const SizedBox(height: 2),
          Text(
            'Mantém 0 runners ociosos quando não há jobs na fila e limita até '
            '${countNoun(desired, 'build simultâneo', 'builds simultâneos')} deste pool.',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
        ],
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          breakpoint: 440,
          spacing: 10,
          runSpacing: 10,
          children: <Widget>[
            TextFormField(
              controller: cpusController,
              autovalidateMode: AutovalidateMode.onUserInteraction,
              keyboardType: const TextInputType.numberWithOptions(
                decimal: true,
              ),
              decoration: InputDecoration(
                labelText: 'Limite de CPU (vCPUs)',
                hintText: isNative ? '4' : '2',
              ),
              validator: cpuValidator,
              onChanged: (_) => onResourcesChanged(),
            ),
            TextFormField(
              controller: memoryController,
              autovalidateMode: AutovalidateMode.onUserInteraction,
              decoration: InputDecoration(
                labelText: 'Limite de memória',
                hintText: isNative ? '8g' : '4g',
                helperText:
                    'Número inteiro + b, k, m ou g. Ex.: 512m, 4g (1,5 GB = 1536m).',
                helperMaxLines: 2,
              ),
              validator: memoryValidator,
              onChanged: (_) => onResourcesChanged(),
            ),
          ],
        ),
        const SizedBox(height: 8),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: isPublic ? false : toolCache,
          title: const Text('Ativar cache de ferramentas entre jobs'),
          subtitle: Text(
            isPublic
                ? 'Bloqueado em repositórios públicos para impedir vazamento entre execuções.'
                : (isNative
                      ? 'Preserva PUB_CACHE e RUNNER_TOOL_CACHE entre builds para acelerar Flutter/SDKs; a pasta de trabalho (_work) continua limpa a cada job.'
                      : 'Volume dedicado (/opt/hostedtoolcache) sem acesso ao disco do host.'),
          ),
          onChanged: isPublic ? null : onToolCacheChanged,
        ),
      ],
    );
  }
}
