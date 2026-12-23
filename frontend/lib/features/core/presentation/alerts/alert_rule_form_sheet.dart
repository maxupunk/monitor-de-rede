import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Formulário completo de Regra de Alerta (`AlertRuleFormDialog`).
Future<bool> showAlertRuleFormSheet({
  required BuildContext context,
  required WidgetRef ref,
  AlertRule? existing,
  int? presetDeviceId,
  String? presetLogRegex,
}) async {
  final result = await showAdaptiveFormSheet<bool>(
    context: context,
    title: existing == null ? 'Nova regra de alerta' : 'Editar regra de alerta',
    subtitle: 'Diga o que observar, onde e por quanto tempo antes de avisar.',
    maxWidth: 640,
    builder: (_) => _AlertRuleFormBody(
      existing: existing,
      presetDeviceId: presetDeviceId,
      presetLogRegex: presetLogRegex,
    ),
  );
  return result == true;
}

/// A condição que cada tipo de regra costuma ter: o ponto de partida ao
/// escolher o tipo numa regra nova.
const Map<String, AlertRuleCondition> _typeDefaults =
    <String, AlertRuleCondition>{
      'device_offline': AlertRuleCondition(
        field: 'status',
        operator: 'eq',
        value: 'down',
      ),
      'latency_high': AlertRuleCondition(
        field: 'latencyMs',
        operator: 'gt',
        value: 200,
      ),
      'http_failure': AlertRuleCondition(
        field: 'statusCode',
        operator: 'gte',
        value: 400,
      ),
      'tcp_failure': AlertRuleCondition(
        field: 'status',
        operator: 'eq',
        value: 'down',
      ),
      'threshold': AlertRuleCondition(
        field: 'cpuUsagePercent',
        operator: 'gt',
        value: 90,
      ),
      'availability': AlertRuleCondition(
        field: 'packetLoss',
        operator: 'gt',
        value: 10,
      ),
      'log_pattern': AlertRuleCondition(
        field: 'logMatchCount',
        operator: 'gte',
        value: 1,
      ),
    };

const List<(String, String)> _ruleTypes = <(String, String)>[
  ('device_offline', 'Dispositivo offline'),
  ('latency_high', 'Latência alta'),
  ('http_failure', 'Falha HTTP'),
  ('tcp_failure', 'Falha TCP'),
  ('threshold', 'Limiar de métrica'),
  ('availability', 'Disponibilidade'),
  ('log_pattern', 'Padrão de Log (Syslog)'),
  ('custom', 'Personalizada'),
];

class _AlertRuleFormBody extends ConsumerStatefulWidget {
  const _AlertRuleFormBody({
    this.existing,
    this.presetDeviceId,
    this.presetLogRegex,
  });

  final AlertRule? existing;
  final int? presetDeviceId;
  final String? presetLogRegex;

  @override
  ConsumerState<_AlertRuleFormBody> createState() => _AlertRuleFormBodyState();
}

class _AlertRuleFormBodyState extends ConsumerState<_AlertRuleFormBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _nameCtrl;
  late final TextEditingController _valueCtrl;
  late final TextEditingController _patternCtrl;
  late final TextEditingController _windowSecondsCtrl;
  late final TextEditingController _durationCtrl;
  late final TextEditingController _recoveryCtrl;
  late final TextEditingController _flapThresholdCtrl;
  late final TextEditingController _cooldownCtrl;

  late String _type;
  late String _field;
  late String _operator;
  late String _severity;
  int? _siteId;
  int? _deviceId;
  int? _monitorId;
  bool _inhibitParent = true;
  bool _enabled = true;

  /// A condição já foi mexida à mão: trocar o tipo não a sobrescreve.
  bool _conditionTouched = false;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final e = widget.existing;
    final isPresetLog = e == null && widget.presetLogRegex != null;
    _type = e?.type ?? (isPresetLog ? 'log_pattern' : 'device_offline');
    final condition = e?.condition ?? _typeDefaults[_type]!;
    _field = condition.field;
    _operator = AlertRuleCondition.normalizeOperator(condition.operator);
    _severity = e?.severity ?? 'warning';
    _siteId = e?.siteId;
    _deviceId = e?.deviceId ?? widget.presetDeviceId;
    _monitorId = e?.monitorId;
    _inhibitParent = e?.inhibitWhenParentDown ?? !isPresetLog;
    _enabled = e?.isEnabled ?? true;

    _nameCtrl = TextEditingController(text: e?.name ?? '');
    _valueCtrl = TextEditingController(text: _valueText(condition.value));
    _patternCtrl = TextEditingController(
      text: e?.condition.pattern ?? widget.presetLogRegex ?? '',
    );
    _windowSecondsCtrl = TextEditingController(
      text: '${e?.condition.windowSeconds ?? 300}',
    );
    _durationCtrl = TextEditingController(
      text: '${e?.durationSeconds ?? (isPresetLog ? 0 : 60)}',
    );
    _recoveryCtrl = TextEditingController(
      text: '${e?.recoveryWindowSeconds ?? 0}',
    );
    _flapThresholdCtrl = TextEditingController(
      text: '${e?.flapThreshold ?? 0}',
    );
    _cooldownCtrl = TextEditingController(
      text: '${e?.notificationCooldownSeconds ?? 0}',
    );
    if (!ref.read(monitorsProvider).catalogsLoaded) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          ref.read(monitorsProvider.notifier).fetchReferenceCatalogs();
        }
      });
    }
  }

  static String _valueText(Object value) =>
      value is double ? '$value'.replaceAll('.', ',') : '$value';

  @override
  void dispose() {
    _nameCtrl.dispose();
    _valueCtrl.dispose();
    _patternCtrl.dispose();
    _windowSecondsCtrl.dispose();
    _durationCtrl.dispose();
    _recoveryCtrl.dispose();
    _flapThresholdCtrl.dispose();
    _cooldownCtrl.dispose();
    super.dispose();
  }

  bool get _isLog => _type == 'log_pattern';

  AlertRuleCondition get _condition {
    final original = widget.existing?.condition;
    final sameField = original?.field == _field;
    final text = _valueCtrl.text;
    return AlertRuleCondition(
      field: _field,
      operator: _operator,
      value: sameField && text == _valueText(original!.value)
          ? original.value
          : alertConditionValue(
              _field,
              text,
              original: sameField ? original!.value : null,
            ),
      pattern: _isLog ? _patternCtrl.text.trim() : null,
      windowSeconds: _isLog
          ? int.tryParse(_windowSecondsCtrl.text.trim())
          : null,
      minSeverity: _isLog ? original?.minSeverity : null,
    );
  }

  /// Uma condição que não mudou não é reenviada: a central guarda nela mais
  /// do que o formulário edita.
  bool get _conditionChanged {
    final original = widget.existing?.condition;
    if (original == null) return true;
    final next = _condition;
    return next.field != original.field ||
        next.operator != original.operator ||
        next.value != original.value ||
        (_isLog &&
            (next.pattern != (original.pattern ?? '') ||
                next.windowSeconds != (original.windowSeconds ?? 300)));
  }

  void _applyType(String type) {
    setState(() {
      _type = type;
      final defaults = _typeDefaults[type];
      // Regra de log só se avalia pela contagem: o resto da condição não vale.
      final mustFit = type == 'log_pattern' && !_field.startsWith('log');
      if (defaults == null || (_conditionTouched && !mustFit)) return;
      if (widget.existing != null && !mustFit) return;
      _field = defaults.field;
      _operator = defaults.operator;
      _valueCtrl.text = _valueText(defaults.value);
      if (type == 'log_pattern') _durationCtrl.text = '0';
    });
  }

  void _applyField(String field) {
    setState(() {
      _conditionTouched = true;
      final before = alertFields[_field];
      _field = field;
      final info = alertFields[field];
      final operators = alertOperatorsFor(field);
      if (!operators.contains(_operator)) _operator = operators.first;
      if (info?.values != null) {
        _valueCtrl.text = info!.values!.keys.first;
      } else if (before?.values != null || (info?.text ?? false)) {
        _valueCtrl.clear();
      }
      if (isTransitionField(field)) _durationCtrl.text = '0';
    });
  }

  Future<void> _submit() async {
    if (_saving) return;
    if (!_formKey.currentState!.validate()) return;
    setState(() {
      _saving = true;
      _error = null;
    });

    int number(TextEditingController ctrl) =>
        int.tryParse(ctrl.text.trim()) ?? 0;
    final payload = <String, dynamic>{
      'name': _nameCtrl.text.trim(),
      'type': _type,
      'severity': _severity,
      'siteId': _siteId,
      'deviceId': _deviceId,
      'monitorId': _monitorId,
      if (_conditionChanged) 'condition': _condition.toJson(),
      'durationSeconds': number(_durationCtrl),
      'recoveryWindowSeconds': number(_recoveryCtrl),
      'flapThreshold': number(_flapThresholdCtrl),
      'notificationCooldownSeconds': number(_cooldownCtrl),
      'inhibitWhenParentDown': _inhibitParent,
      'enabled': _enabled,
      'isEnabled': _enabled,
    };

    final notifier = ref.read(alertsProvider.notifier);
    final ok = widget.existing == null
        ? await notifier.createAlertRule(payload)
        : await notifier.updateAlertRule(widget.existing!.id, payload);

    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop(true);
    } else {
      setState(() {
        _saving = false;
        _error = ref.read(alertsProvider).error ?? 'Erro ao salvar regra.';
      });
    }
  }

  /// O que a regra vai fazer, antes de salvar.
  String _preview(MonitorsState refs) {
    final seconds = int.tryParse(_durationCtrl.text.trim()) ?? 0;
    final recovery = int.tryParse(_recoveryCtrl.text.trim()) ?? 0;
    final wait = seconds > 0 ? ' por ${formatDurationSeconds(seconds)}' : '';
    final scope = describeScope(
      refs,
      siteId: _siteId,
      deviceId: _deviceId,
      monitorId: _monitorId,
    );
    final closes = recovery > 0
        ? 'Fecha depois de ${formatDurationSeconds(recovery)} sem o problema.'
        : 'Fecha na primeira checagem normal.';
    return 'Abre um alerta de nível ${alertSeverityLabel(_severity)} quando: '
        '${describeAlertCondition(_condition)}$wait. '
        'Vale para: ${scope == 'Global' ? 'todos os itens' : scope}. $closes'
        '${_enabled ? '' : ' A regra fica desligada até você ativá-la.'}';
  }

  FormFieldValidator<String> _seconds(int max) =>
      FormValidators.compose(<FormFieldValidator<String>>[
        FormValidators.required('Informe um número (0 desliga).'),
        FormValidators.integerRange(0, max),
      ]);

  String? _validateDuration(String? value) {
    final error = _seconds(86400)(value);
    if (error != null) return error;
    if (isTransitionField(_field) && int.parse(value!.trim()) > 0) {
      return 'A mudança dura um instante: use 0.';
    }
    return null;
  }

  Widget _number(
    TextEditingController ctrl,
    String label,
    String helper, {
    String? unit = 's',
    int max = 86400,
    FormFieldValidator<String>? validator,
  }) => TextFormField(
    controller: ctrl,
    keyboardType: TextInputType.number,
    decoration: InputDecoration(
      labelText: label,
      helperText: helper,
      helperMaxLines: 3,
      suffixText: unit,
    ),
    validator: validator ?? _seconds(max),
    onChanged: (_) => setState(() {}),
  );

  Widget _valueField() {
    final info = alertFields[_field];
    final values = info?.values;
    if (values != null) {
      final current = _valueCtrl.text;
      return AppDropdownFormField<String>(
        key: ValueKey<String>('value-$_field-$current'),
        initialValue: current,
        decoration: const InputDecoration(labelText: 'Valor de referência'),
        items: <DropdownMenuItem<String>>[
          for (final entry in values.entries)
            DropdownMenuItem(value: entry.key, child: Text(entry.value)),
          if (!values.containsKey(current))
            DropdownMenuItem(value: current, child: Text(current)),
        ],
        onChanged: (v) {
          if (v == null) return;
          setState(() {
            _conditionTouched = true;
            _valueCtrl.text = v;
          });
        },
      );
    }
    final mustBeNumber =
        (info?.isNumeric ?? false) ||
        const <String>['gt', 'gte', 'lt', 'lte'].contains(_operator);
    return TextFormField(
      controller: _valueCtrl,
      keyboardType: mustBeNumber
          ? const TextInputType.numberWithOptions(decimal: true, signed: true)
          : null,
      decoration: InputDecoration(
        labelText: _isLog ? 'Ocorrências mínimas' : 'Valor de referência',
        suffixText: info?.unit,
      ),
      validator: (value) {
        if ((value ?? '').trim().isEmpty) return 'Informe o valor.';
        if (mustBeNumber && parseUserDecimal(value) == null) {
          return 'Informe um número.';
        }
        return null;
      },
      onChanged: (_) => setState(() => _conditionTouched = true),
    );
  }

  @override
  Widget build(BuildContext context) {
    final refs = ref.watch(monitorsProvider);
    final hasCustomType = !_ruleTypes.any((t) => t.$1 == _type);
    final fields = <String>[
      if (!alertFields.containsKey(_field)) _field,
      ...alertFields.keys.where(
        (f) =>
            _isLog ? f == 'logMatchCount' : f != 'logMatchCount' || f == _field,
      ),
      if (_isLog &&
          _field != 'logMatchCount' &&
          alertFields.containsKey(_field))
        _field,
    ];
    final operators = <String>[
      ...alertOperatorsFor(_field),
      if (!alertOperatorsFor(_field).contains(_operator)) _operator,
    ];
    const severities = <String>['info', 'warning', 'critical'];
    final knownDevice = refs.devices.any((d) => d.id == _deviceId);

    return Form(
      key: _formKey,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          TextFormField(
            controller: _nameCtrl,
            decoration: const InputDecoration(labelText: 'Nome da regra'),
            validator: FormValidators.required('Informe o nome da regra.'),
          ),
          const SizedBox(height: 12),
          ResponsiveFieldRow(
            breakpoint: 480,
            children: <Widget>[
              AppDropdownFormField<String>(
                initialValue: _type,
                decoration: const InputDecoration(labelText: 'Tipo'),
                items: <DropdownMenuItem<String>>[
                  for (final (value, label) in _ruleTypes)
                    DropdownMenuItem(value: value, child: Text(label)),
                  if (hasCustomType)
                    DropdownMenuItem(value: _type, child: Text(_type)),
                ],
                onChanged: (v) {
                  if (v != null) _applyType(v);
                },
              ),
              AppDropdownFormField<String>(
                initialValue: severities.contains(_severity)
                    ? _severity
                    : 'warning',
                decoration: const InputDecoration(labelText: 'Severidade'),
                items: <DropdownMenuItem<String>>[
                  for (final s in severities)
                    DropdownMenuItem(
                      value: s,
                      child: Text(alertSeverityLabel(s)),
                    ),
                ],
                onChanged: (v) {
                  if (v != null) setState(() => _severity = v);
                },
              ),
            ],
          ),
          const SizedBox(height: 12),
          AppDropdownFormField<String>(
            key: ValueKey<String>('field-$_isLog-$_field'),
            initialValue: _field,
            decoration: const InputDecoration(labelText: 'O que observar'),
            items: <DropdownMenuItem<String>>[
              for (final f in fields)
                DropdownMenuItem(
                  value: f,
                  child: Text(alertFields[f]?.label ?? f),
                ),
            ],
            onChanged: (v) {
              if (v != null && v != _field) _applyField(v);
            },
          ),
          const SizedBox(height: 12),
          ResponsiveFieldRow(
            breakpoint: 480,
            children: <Widget>[
              AppDropdownFormField<String>(
                key: ValueKey<String>('operator-$_field-$_operator'),
                initialValue: _operator,
                decoration: const InputDecoration(labelText: 'Comparação'),
                items: <DropdownMenuItem<String>>[
                  for (final o in operators)
                    DropdownMenuItem(
                      value: o,
                      child: Text(alertOperators[o] ?? o),
                    ),
                ],
                onChanged: (v) {
                  if (v == null) return;
                  setState(() {
                    _conditionTouched = true;
                    _operator = v;
                  });
                },
              ),
              _valueField(),
            ],
          ),
          if (_isLog) ...<Widget>[
            const SizedBox(height: 12),
            ResponsiveFieldRow(
              breakpoint: 480,
              children: <Widget>[
                TextFormField(
                  controller: _patternCtrl,
                  decoration: const InputDecoration(
                    labelText: 'Expressão regular (Syslog)',
                    hintText: '(?i)failed password|auth failure',
                  ),
                  validator: FormValidators.required(
                    'Informe a expressão regular de log.',
                  ),
                ),
                _number(
                  _windowSecondsCtrl,
                  'Janela de contagem',
                  'Conta as ocorrências neste intervalo.',
                  validator:
                      FormValidators.compose(<FormFieldValidator<String>>[
                        FormValidators.required(),
                        FormValidators.integerRange(10, 86400),
                      ]),
                ),
              ],
            ),
          ],
          const SizedBox(height: 12),
          if (_monitorId != null || _siteId != null) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.info,
              child: Wrap(
                spacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  Text(
                    'Esta regra vale só para: '
                    '${describeScope(refs, siteId: _siteId, monitorId: _monitorId)}.',
                  ),
                  TextButton(
                    onPressed: () => setState(() {
                      _monitorId = null;
                      _siteId = null;
                    }),
                    child: const Text('Remover esse limite'),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
          AppDropdownFormField<int?>(
            key: ValueKey<String>('device-$knownDevice-$_deviceId'),
            initialValue: _deviceId,
            decoration: const InputDecoration(
              labelText: 'Dispositivo (opcional)',
            ),
            items: <DropdownMenuItem<int?>>[
              const DropdownMenuItem<int?>(
                value: null,
                child: Text('Todos os dispositivos'),
              ),
              if (_deviceId != null && !knownDevice)
                DropdownMenuItem<int?>(
                  value: _deviceId,
                  child: Text('Dispositivo #$_deviceId'),
                ),
              for (final d in refs.devices)
                DropdownMenuItem<int?>(value: d.id, child: Text(d.name)),
            ],
            onChanged: (v) => setState(() {
              _deviceId = v;
              // O limite era de um monitor ou site do dispositivo anterior:
              // junto com o novo, a regra não valeria para ninguém.
              if (v != null) {
                _monitorId = null;
                _siteId = null;
              }
            }),
          ),
          const SizedBox(height: 12),
          ResponsiveFieldRow(
            breakpoint: 480,
            children: <Widget>[
              _number(
                _durationCtrl,
                'Confirmar por',
                'Só avisa se o problema durar isso. 0 avisa na hora.',
                validator: _validateDuration,
              ),
              _number(
                _recoveryCtrl,
                'Estabilizar por',
                'Tempo sem o problema antes de fechar o alerta.',
              ),
            ],
          ),
          const SizedBox(height: 12),
          ResponsiveFieldRow(
            breakpoint: 480,
            children: <Widget>[
              _number(
                _flapThresholdCtrl,
                'Recaídas para marcar "oscilando"',
                '0 desliga. Só vale com a estabilização acima de 0.',
                unit: null,
                max: 1000,
              ),
              _number(
                _cooldownCtrl,
                'Intervalo entre avisos',
                'Tempo mínimo entre duas notificações. 0 desliga.',
              ),
            ],
          ),
          const SizedBox(height: 8),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: _inhibitParent,
            onChanged: (v) => setState(() => _inhibitParent = v),
            title: const Text('Suprimir se o equipamento-pai estiver fora'),
          ),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: _enabled,
            onChanged: (v) => setState(() => _enabled = v),
            title: const Text('Regra ativa'),
          ),
          const SizedBox(height: 8),
          NestedPanel(tone: SemanticTone.info, child: Text(_preview(refs))),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 12),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          const SizedBox(height: 14),
          FilledButton.icon(
            onPressed: _saving ? null : _submit,
            icon: _saving
                ? const SizedBox(
                    width: 18,
                    height: 18,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.save_outlined),
            label: Text(
              widget.existing == null ? 'Criar regra' : 'Salvar regra',
            ),
          ),
        ],
      ),
    );
  }
}
