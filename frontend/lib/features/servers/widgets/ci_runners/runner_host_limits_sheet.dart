import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre a folha/diálogo para configurar os limites de runners de um servidor.
Future<RunnerHostView?> showRunnerHostLimitsSheet(
  BuildContext context, {
  required RunnerHostView host,
}) {
  return showAdaptiveFormSheet<RunnerHostView>(
    context: context,
    title: 'Limites de runners · ${host.agentName}',
    subtitle: <String>[
      host.agentOnline ? 'Servidor online' : 'Servidor offline',
      if (host.supportsNative && !host.supportsDocker)
        'Windows · Modo nativo (Job Object)'
      else if (host.supportsNative && host.supportsDocker)
        'Windows · Nativo + Docker'
      else if (host.os != null && host.os!.isNotEmpty)
        '${host.os!} · Docker',
    ].join(' · '),
    maxWidth: 520,
    builder: (_) => RunnerHostLimitsBody(host: host),
  );
}

/// Corpo do formulário de limites de runners por servidor (exposto para testes).
class RunnerHostLimitsBody extends ConsumerStatefulWidget {
  const RunnerHostLimitsBody({super.key, required this.host});

  final RunnerHostView host;

  @override
  ConsumerState<RunnerHostLimitsBody> createState() =>
      _RunnerHostLimitsBodyState();
}

class _RunnerHostLimitsBodyState extends ConsumerState<RunnerHostLimitsBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _cpusCtrl;
  late final TextEditingController _memoryCtrl;
  late int _maxRunners;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _maxRunners = widget.host.maxRunners.clamp(0, kMaxRunnersPerHost);
    _cpusCtrl = TextEditingController(
      text: widget.host.cpus != null
          ? formatDecimal(widget.host.cpus, maxDigits: 2)
          : '',
    );
    _memoryCtrl = TextEditingController(text: widget.host.memory ?? '');
  }

  @override
  void dispose() {
    _cpusCtrl.dispose();
    _memoryCtrl.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    if (!(_formKey.currentState?.validate() ?? false)) return;
    final cpusText = _cpusCtrl.text.trim();
    final cpus = cpusText.isEmpty ? null : parseUserDecimal(cpusText);
    final memoryText = _memoryCtrl.text.trim();
    final memory = memoryText.isEmpty ? null : memoryText;

    setState(() {
      _saving = true;
      _error = null;
    });

    try {
      final updated = await ref
          .read(ciRunnersProvider.notifier)
          .updateHostLimits(
            widget.host.agentId,
            RunnerHostLimitsInput(
              maxRunners: _maxRunners,
              cpus: cpus,
              memory: memory,
            ),
          );
      if (!mounted) return;
      Navigator.of(context).pop(updated);
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível salvar os limites do servidor.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;

    return Form(
      key: _formKey,
      autovalidateMode: AutovalidateMode.onUserInteraction,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            'Runners ao mesmo tempo neste servidor',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          Row(
            children: <Widget>[
              IconButton(
                tooltip: 'Diminuir limite',
                onPressed: _saving || _maxRunners <= 0
                    ? null
                    : () => setState(() => _maxRunners--),
                icon: const Icon(Icons.remove_circle_outline),
              ),
              SizedBox(
                width: 40,
                child: Text(
                  '$_maxRunners',
                  textAlign: TextAlign.center,
                  style: context.textTheme.titleMedium?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
              ),
              IconButton(
                tooltip: 'Aumentar limite',
                onPressed: _saving || _maxRunners >= kMaxRunnersPerHost
                    ? null
                    : () => setState(() => _maxRunners++),
                icon: const Icon(Icons.add_circle_outline),
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  '0 desliga os runners neste servidor',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 14),
          ResponsiveFieldRow(
            breakpoint: 440,
            spacing: 10,
            runSpacing: 12,
            children: <Widget>[
              TextFormField(
                controller: _cpusCtrl,
                enabled: !_saving,
                keyboardType: const TextInputType.numberWithOptions(
                  decimal: true,
                ),
                decoration: const InputDecoration(
                  labelText: 'Teto de CPU por runner (vCPUs)',
                  hintText: 'Ex.: 2 ou 1,5',
                  helperText: 'Opcional (vazio = sem teto)',
                ),
                validator: FormValidators.positiveDecimal(),
              ),
              TextFormField(
                controller: _memoryCtrl,
                enabled: !_saving,
                decoration: const InputDecoration(
                  labelText: 'Teto de memória por runner',
                  hintText: '4g',
                  helperText: 'Ex.: 4g, 2048m (vazio = sem teto)',
                ),
                validator: FormValidators.dockerMemory(),
              ),
            ],
          ),
          const SizedBox(height: 14),
          NestedPanel(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  'Em uso agora: ${widget.host.liveRunners}',
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  'Reduzir não interrompe runners em execução.',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          const SizedBox(height: 16),
          Align(
            alignment: Alignment.centerRight,
            child: FilledButton.icon(
              onPressed: _saving ? null : _save,
              icon: _saving
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.save_outlined, size: 18),
              label: Text(_saving ? 'Salvando…' : 'Salvar limites'),
            ),
          ),
        ],
      ),
    );
  }
}
