import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_labels_editor.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_scaling_mode_picker.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o diálogo / bottom sheet de edição de um pool de runners.
Future<void> showEditRunnerPoolDialog(
  BuildContext context, {
  required RunnerPoolView pool,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Editar pool · ${pool.name}',
    subtitle: pool.targetLabel,
    maxWidth: 560,
    builder: (_) => EditRunnerPoolBody(pool: pool),
  );
}

/// Corpo do formulário de edição de um pool de runners (exposto para testes).
class EditRunnerPoolBody extends ConsumerStatefulWidget {
  const EditRunnerPoolBody({super.key, required this.pool});

  final RunnerPoolView pool;

  @override
  ConsumerState<EditRunnerPoolBody> createState() => _EditRunnerPoolBodyState();
}

class _EditRunnerPoolBodyState extends ConsumerState<EditRunnerPoolBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _nameCtrl;
  late final TextEditingController _cpusCtrl;
  late final TextEditingController _memoryCtrl;
  late List<String> _labels;
  late String _scalingMode;
  late int _desired;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _nameCtrl = TextEditingController(text: widget.pool.name);
    _cpusCtrl = TextEditingController(
      text: widget.pool.cpus != null
          ? formatDecimal(widget.pool.cpus, maxDigits: 2)
          : '',
    );
    _memoryCtrl = TextEditingController(text: widget.pool.memory ?? '');
    _labels = List<String>.from(widget.pool.customLabels);
    _scalingMode = widget.pool.scalingMode;
    _desired = widget.pool.desiredRunners;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _cpusCtrl.dispose();
    _memoryCtrl.dispose();
    super.dispose();
  }

  int _effectiveDesired(int maxDesired) {
    final minDesired = _scalingMode == 'on_demand' ? 1 : 0;
    if (maxDesired <= 0) return minDesired;
    final upper = maxDesired < minDesired ? minDesired : maxDesired;
    return _desired.clamp(minDesired, upper);
  }

  Future<void> _save(int maxDesired) async {
    final name = _nameCtrl.text.trim();
    if (name.isEmpty) {
      setState(() => _error = 'Informe um nome para o pool.');
      return;
    }
    if (!(_formKey.currentState?.validate() ?? false)) return;
    final cpusText = _cpusCtrl.text.trim();
    final cpus = cpusText.isEmpty ? null : parseUserDecimal(cpusText);
    final desiredToSave = _effectiveDesired(maxDesired);
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .updatePool(
            widget.pool.id,
            RunnerPoolPatch(
              name: name,
              labels: _labels,
              desiredRunners: desiredToSave,
              cpus: cpus,
              memory: _memoryCtrl.text.trim(),
              scalingMode: _scalingMode,
            ),
          );
      if (mounted) Navigator.of(context).pop();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err, fallback: 'Erro ao salvar alterações.');
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final hostLimits = ref
        .watch(ciRunnersProvider)
        .hostFor(widget.pool.agentId);
    final maxDesired = hostLimits?.maxRunners ?? kMaxRunnersPerHost;
    final minDesired = _scalingMode == 'on_demand' ? 1 : 0;
    final effectiveDesired = _effectiveDesired(maxDesired);

    return Form(
      key: _formKey,
      autovalidateMode: AutovalidateMode.onUserInteraction,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          TextField(
            controller: _nameCtrl,
            decoration: const InputDecoration(labelText: 'Nome do pool'),
          ),
          const SizedBox(height: 12),
          RunnerScalingModePicker(
            scalingMode: _scalingMode,
            isNative: widget.pool.isNative,
            onChanged: (nextMode) => setState(() {
              _scalingMode = nextMode;
              if (nextMode == 'on_demand' && _desired < 1 && maxDesired > 0) {
                _desired = 1;
              }
            }),
          ),
          const SizedBox(height: 12),
          RunnerLabelsEditor(
            labels: _labels,
            isNative: widget.pool.isNative,
            inputLabel: 'Adicionar rótulo',
            onChanged: (nextLabels) => setState(() => _labels = nextLabels),
          ),
          const SizedBox(height: 12),
          Row(
            children: <Widget>[
              Flexible(
                child: Text(
                  _scalingMode == 'on_demand'
                      ? 'Máximo de builds simultâneos:'
                      : 'Quantidade desejada:',
                ),
              ),
              const SizedBox(width: 8),
              IconButton(
                tooltip: 'Diminuir',
                onPressed: effectiveDesired > minDesired
                    ? () => setState(() => _desired = effectiveDesired - 1)
                    : null,
                icon: const Icon(Icons.remove_circle_outline),
              ),
              Text(
                '$effectiveDesired',
                style: context.textTheme.titleMedium?.copyWith(
                  fontWeight: FontWeight.w800,
                ),
              ),
              IconButton(
                tooltip: 'Aumentar',
                onPressed: effectiveDesired < maxDesired
                    ? () => setState(() => _desired = effectiveDesired + 1)
                    : null,
                icon: const Icon(Icons.add_circle_outline),
              ),
            ],
          ),
          const SizedBox(height: 10),
          ResponsiveFieldRow(
            breakpoint: 440,
            spacing: 10,
            runSpacing: 10,
            children: <Widget>[
              TextFormField(
                controller: _cpusCtrl,
                keyboardType: const TextInputType.numberWithOptions(
                  decimal: true,
                ),
                decoration: const InputDecoration(
                  labelText: 'Limite de CPU (vCPUs)',
                  hintText: '2',
                  errorMaxLines: 3,
                ),
                validator: FormValidators.compose(<FormFieldValidator<String>>[
                  if (widget.pool.cpus != null)
                    FormValidators.required(
                      'Informe um valor: vazio não remove o limite atual (${formatDecimal(widget.pool.cpus, maxDigits: 2)} vCPU).',
                    ),
                  FormValidators.positiveDecimal(
                    max: hostLimits?.cpus ?? 1024,
                    maxMessage: hostLimits?.cpus != null
                        ? 'Não pode ultrapassar o teto do servidor (${formatDecimal(hostLimits!.cpus, maxDigits: 2)} vCPU).'
                        : null,
                  ),
                ]),
              ),
              TextFormField(
                controller: _memoryCtrl,
                decoration: const InputDecoration(
                  labelText: 'Limite de memória',
                  hintText: '4g',
                  errorMaxLines: 3,
                ),
                validator: FormValidators.compose(<FormFieldValidator<String>>[
                  if (widget.pool.memory?.trim().isNotEmpty ?? false)
                    FormValidators.required(
                      'Informe um valor: vazio não remove o limite atual (${widget.pool.memory}).',
                    ),
                  FormValidators.dockerMemory(
                    maxBytes: FormValidators.parseDockerMemoryBytes(
                      hostLimits?.memory,
                    ),
                    maxMessage: hostLimits?.memory != null
                        ? 'Não pode ultrapassar o teto do servidor (${hostLimits!.memory}).'
                        : null,
                  ),
                ]),
              ),
            ],
          ),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          const SizedBox(height: 16),
          Align(
            alignment: Alignment.centerRight,
            child: FilledButton.icon(
              onPressed: _saving ? null : () => _save(maxDesired),
              icon: const Icon(Icons.save_outlined, size: 18),
              label: Text(_saving ? 'Salvando…' : 'Salvar alterações'),
            ),
          ),
        ],
      ),
    );
  }
}
