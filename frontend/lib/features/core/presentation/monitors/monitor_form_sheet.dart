import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Tipos que a central sabe executar, na ordem do formulário.
const List<(String, String)> kMonitorKinds = <(String, String)>[
  ('ping', 'Ping (ICMP)'),
  ('tcp', 'TCP (Porta)'),
  ('http', 'HTTP'),
  ('https', 'HTTPS'),
  ('dns', 'DNS'),
  ('snmp', 'SNMP'),
  ('container', 'Container Docker'),
  ('host_resources', 'Recursos do Host'),
];

/// Rótulos dos tipos que existem no banco mas não se criam por aqui.
const Map<String, String> _otherKinds = <String, String>{
  'ssl': 'SSL / Certificado (sem execução)',
  'tls': 'SSL / Certificado (sem execução)',
  'port_scan': 'Varredura de Portas (sem execução)',
  kSystemHealthKind: 'Saúde do NetMonitor',
};

/// O monitor da própria central: só o intervalo é do operador.
const String kSystemHealthKind = 'system_health';

String monitorKindLabel(String type) =>
    kMonitorKinds.where((k) => k.$1 == type).firstOrNull?.$2 ??
    _otherKinds[type] ??
    type.toUpperCase();

/// As medidas que a coleta SNMP reconhece em `metric`. Outra qualquer não
/// mede nada: sem dispositivo fica sempre fora do ar; com ele, sempre no ar.
const List<(String, String)> kSnmpModes = <(String, String)>[
  ('uptime', 'Tempo ligado (uptime)'),
  ('cpu_usage', 'Uso de CPU'),
  ('memory_usage', 'Uso de memória'),
  ('interface_status', 'Estado de interface'),
  ('interface_traffic', 'Tráfego de interface (bps)'),
  ('sensor', 'Valor de um OID'),
];

String snmpModeLabel(String mode) =>
    kSnmpModes.where((m) => m.$1 == _normalizeSnmpMode(mode)).firstOrNull?.$2 ??
    mode;

String _normalizeSnmpMode(Object? raw) {
  final mode = (raw ?? 'uptime').toString().trim();
  return switch (mode) {
    'cpu' => 'cpu_usage',
    'memory' => 'memory_usage',
    'traffic' => 'interface_traffic',
    'interface' || 'status' => 'interface_status',
    'oid' => 'sensor',
    '' => 'uptime',
    _ => mode,
  };
}

const List<int> _defaultHttpCodes = <int>[200, 201, 202, 204, 301, 302];

/// Teto de repetições que a central aplica (`MAX_RETRIES`).
const int _maxRetries = 5;

/// Os códigos que o monitor aceita hoje, na mesma leitura da central: um
/// `expectedStatus` diferente de 200 vale sozinho.
List<int> _savedHttpCodes(Map<String, dynamic> cfg) {
  final codes = cfg['acceptedStatusCodes'];
  final expected = parseIntOrNull(cfg['expectedStatus']);
  if (codes is List) {
    return <int>{
      ...codes.map(parseIntOrNull).whereType<int>(),
      ?expected,
    }.toList(growable: false);
  }
  return expected != null && expected != 200
      ? <int>[expected]
      : _defaultHttpCodes;
}

/// As chaves da configuração que apontam o alvo, de todos os tipos.
const List<String> _targetKeys = <String>['host', 'url', 'domain', 'container'];

const List<String> _dnsRecordTypes = <String>[
  'A',
  'AAAA',
  'CNAME',
  'MX',
  'TXT',
  'NS',
];

String _interfaceChoiceKey(DeviceInterfaceRef intf) =>
    intf.ifIndex != null ? 'idx:${intf.ifIndex}' : 'name:${intf.name}';

/// Abre o formulário de criação/edição de monitor (todos os tipos e modos SNMP).
Future<bool> showMonitorFormSheet({
  required BuildContext context,
  required WidgetRef ref,
  MonitorModel? existing,
  int? presetDeviceId,
}) async {
  final result = await showAdaptiveFormSheet<bool>(
    context: context,
    title: existing == null ? 'Novo monitor' : 'Editar monitor',
    subtitle: 'Escolha o que verificar, onde e de quanto em quanto tempo.',
    maxWidth: 640,
    builder: (sheetCtx) =>
        _MonitorFormBody(existing: existing, presetDeviceId: presetDeviceId),
  );
  return result == true;
}

class _MonitorFormBody extends ConsumerStatefulWidget {
  const _MonitorFormBody({this.existing, this.presetDeviceId});

  final MonitorModel? existing;
  final int? presetDeviceId;

  @override
  ConsumerState<_MonitorFormBody> createState() => _MonitorFormBodyState();
}

class _MonitorFormBodyState extends ConsumerState<_MonitorFormBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _nameCtrl;
  late final TextEditingController _targetCtrl;
  late final TextEditingController _portCtrl;
  late final TextEditingController _intervalCtrl;
  late final TextEditingController _retryCtrl;
  late final TextEditingController _oidCtrl;
  late final TextEditingController _ifIndexCtrl;
  late final TextEditingController _httpCodesCtrl;
  late final TextEditingController _dnsServerCtrl;
  late final TextEditingController _cpuMaxCtrl;
  late final TextEditingController _memoryMaxCtrl;
  late final TextEditingController _diskMaxCtrl;

  late String _type;
  late String _snmpMode;
  late String _recordType;
  bool _requireHealthy = false;
  int? _deviceId;
  int? _probeId;
  bool _enabled = true;
  bool _saving = false;
  bool _loadingIfs = false;
  String? _interfacesError;
  List<DeviceInterfaceRef> _interfaces = const <DeviceInterfaceRef>[];

  /// A interface salva: continua na lista mesmo que o dispositivo não responda.
  DeviceInterfaceRef? _savedInterface;
  String? _selectedInterfaceKey;
  String? _error;

  bool get _isNew => widget.existing == null;
  bool get _isManaged => widget.existing?.type == kSystemHealthKind;
  bool get _isHttp => _type == 'http' || _type == 'https';
  bool get _isInterfaceMode =>
      _snmpMode == 'interface_status' || _snmpMode == 'interface_traffic';

  /// A coleta SNMP de um dispositivo é uma só, no intervalo dele.
  bool get _usesDeviceInterval => _type == 'snmp' && _deviceId != null;

  @override
  void initState() {
    super.initState();
    final e = widget.existing;
    _type = e?.type ?? 'ping';
    _deviceId = e?.deviceId ?? widget.presetDeviceId;
    _probeId = e?.probeId;
    _enabled = e?.isEnabled ?? true;
    final cfg = e?.configuration ?? const <String, dynamic>{};
    _snmpMode = _normalizeSnmpMode(cfg['metric'] ?? cfg['mode']);
    final savedIfIndex = parseIntOrNull(cfg['ifIndex']);
    final savedIfName = (cfg['ifName'] ?? '').toString().trim();
    if (savedIfIndex != null || savedIfName.isNotEmpty) {
      _savedInterface = DeviceInterfaceRef(
        id: 0,
        name: savedIfName.isEmpty ? 'Interface $savedIfIndex' : savedIfName,
        ifIndex: savedIfIndex,
      );
      _selectedInterfaceKey = _interfaceChoiceKey(_savedInterface!);
    }

    _nameCtrl = TextEditingController(text: e?.name ?? '');
    _targetCtrl = TextEditingController(
      text: e == null
          ? ''
          : (e.type == 'dns' ? (cfg['domain'] ?? e.target) : e.target)
                .toString(),
    );
    _portCtrl = TextEditingController(
      text: '${e?.port ?? parseIntOrNull(cfg['port']) ?? ''}',
    );
    _intervalCtrl = TextEditingController(text: '${e?.intervalSeconds ?? ''}');
    _retryCtrl = TextEditingController(
      text: '${math.min(e?.retryCount ?? 3, _maxRetries)}',
    );
    _oidCtrl = TextEditingController(text: (cfg['oid'] ?? '').toString());
    _ifIndexCtrl = TextEditingController(text: '${savedIfIndex ?? ''}');
    _httpCodesCtrl = TextEditingController(
      text: _savedHttpCodes(cfg).join(', '),
    );
    _dnsServerCtrl = TextEditingController(
      text: (cfg['dnsServer'] ?? '').toString(),
    );
    _recordType = (cfg['recordType'] ?? 'A').toString().toUpperCase();
    _requireHealthy = cfg['requireHealthy'] == true;
    String limit(String key) =>
        (cfg[key] ?? 90).toString().replaceAll('.', ',');
    _cpuMaxCtrl = TextEditingController(text: limit('cpuMaxPercent'));
    _memoryMaxCtrl = TextEditingController(text: limit('memoryMaxPercent'));
    _diskMaxCtrl = TextEditingController(text: limit('diskMaxPercent'));

    WidgetsBinding.instance.addPostFrameCallback((_) async {
      if (!mounted) return;
      if (_deviceId != null && _type == 'snmp') _loadInterfaces(_deviceId!);
      if (!ref.read(monitorsProvider).catalogsLoaded) {
        await ref.read(monitorsProvider.notifier).fetchReferenceCatalogs();
      }
      if (mounted && _isNew && _deviceId != null) _fillFromDevice(_deviceId!);
    });
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _targetCtrl.dispose();
    _portCtrl.dispose();
    _intervalCtrl.dispose();
    _retryCtrl.dispose();
    _oidCtrl.dispose();
    _ifIndexCtrl.dispose();
    _httpCodesCtrl.dispose();
    _dnsServerCtrl.dispose();
    _cpuMaxCtrl.dispose();
    _memoryMaxCtrl.dispose();
    _diskMaxCtrl.dispose();
    super.dispose();
  }

  void _fillFromDevice(int deviceId) {
    final ip = ref
        .read(monitorsProvider)
        .devices
        .where((d) => d.id == deviceId)
        .firstOrNull
        ?.ipAddress;
    final byAddress = const <String>['ping', 'tcp', 'snmp'].contains(_type);
    if (ip != null && byAddress && _targetCtrl.text.trim().isEmpty) {
      _targetCtrl.text = ip;
    }
  }

  Future<void> _loadInterfaces(int deviceId, {bool scan = false}) async {
    setState(() {
      _loadingIfs = true;
      _interfacesError = null;
    });
    final notifier = ref.read(monitorsProvider.notifier);
    List<DeviceInterfaceRef>? list;
    String? error;
    try {
      list = scan
          ? await notifier.scanDeviceInterfaces(deviceId)
          : await notifier.fetchDeviceInterfaces(deviceId);
    } catch (err) {
      error = describeActionError(err);
    }
    if (!mounted || _deviceId != deviceId) return;
    setState(() {
      _interfaces = list ?? _interfaces;
      _interfacesError = error;
      _loadingIfs = false;
    });
  }

  void _changeDevice(int? id) {
    setState(() {
      _deviceId = id;
      _interfaces = const <DeviceInterfaceRef>[];
      _interfacesError = null;
      _loadingIfs = false;
      if (id != widget.existing?.deviceId) {
        _savedInterface = null;
        _selectedInterfaceKey = null;
      }
      if (_deviceId != null && _snmpMode == 'sensor' && !_hasSensorKey) {
        _snmpMode = 'uptime';
      }
    });
    if (id == null) return;
    _fillFromDevice(id);
    if (_type == 'snmp') _loadInterfaces(id);
  }

  void _changeType(String type) {
    setState(() {
      // O alvo de um tipo não serve ao outro (URL × endereço × container).
      final sameTarget =
          (_isHttp && (type == 'http' || type == 'https')) ||
          (const <String>['ping', 'tcp', 'snmp'].contains(_type) &&
              const <String>['ping', 'tcp', 'snmp'].contains(type));
      _type = type;
      if (!sameTarget) _targetCtrl.clear();
    });
    final deviceId = _deviceId;
    if (deviceId == null) return;
    _fillFromDevice(deviceId);
    if (type == 'snmp') _loadInterfaces(deviceId);
  }

  bool get _hasSensorKey =>
      widget.existing?.type == 'snmp' &&
      widget.existing?.deviceId == _deviceId &&
      widget.existing?.configuration['sensorKey'] != null;

  List<int>? _parseCodes(String? text) {
    final parts = (text ?? '')
        .split(RegExp(r'[,;\s]+'))
        .where((p) => p.isNotEmpty);
    final codes = <int>[];
    for (final part in parts) {
      final code = int.tryParse(part);
      if (code == null || code < 100 || code > 599) return null;
      codes.add(code);
    }
    return codes;
  }

  List<DeviceInterfaceRef> get _interfaceOptions => <DeviceInterfaceRef>[
    if (_savedInterface != null &&
        !_interfaces.any(
          (i) =>
              _interfaceChoiceKey(i) == _interfaceChoiceKey(_savedInterface!),
        ))
      _savedInterface!,
    ..._interfaces,
  ];

  /// A configuração do tipo escolhido. Trocar de tipo começa do zero: as
  /// chaves do antigo ficariam apontando o alvo errado.
  Map<String, dynamic> _buildConfiguration(String type, String target) {
    final existing = widget.existing;
    bool isHttp(String? t) => t == 'http' || t == 'https';
    final keeps =
        existing != null &&
        (existing.type == type || (isHttp(existing.type) && isHttp(type)));
    final cfg = <String, dynamic>{if (keeps) ...existing.configuration};
    _targetKeys.forEach(cfg.remove);
    switch (type) {
      case 'http' || 'https':
        cfg['url'] = target;
        cfg.remove('expectedStatus');
        final codes = _parseCodes(_httpCodesCtrl.text) ?? const <int>[];
        if (codes.isEmpty) {
          cfg.remove('acceptedStatusCodes');
        } else {
          cfg['acceptedStatusCodes'] = codes;
        }
      case 'dns':
        cfg['domain'] = target;
        cfg['recordType'] = _recordType;
        final server = _dnsServerCtrl.text.trim();
        if (server.isEmpty) {
          cfg.remove('dnsServer');
        } else {
          cfg['dnsServer'] = server;
        }
      case 'container':
        cfg['container'] = target;
        cfg['requireHealthy'] = _requireHealthy;
      case 'host_resources':
        cfg['cpuMaxPercent'] = _limit(_cpuMaxCtrl);
        cfg['memoryMaxPercent'] = _limit(_memoryMaxCtrl);
        cfg['diskMaxPercent'] = _limit(_diskMaxCtrl);
      default:
        if (target.isNotEmpty) cfg['host'] = target;
    }
    if (type == 'tcp') cfg['port'] = int.tryParse(_portCtrl.text.trim());
    if (type == 'snmp') _applySnmp(cfg);
    return cfg;
  }

  void _applySnmp(Map<String, dynamic> cfg) {
    cfg['metric'] = _snmpMode;
    cfg['mode'] = _snmpMode;
    if (_snmpMode == 'sensor') {
      final oid = _oidCtrl.text.trim();
      if (oid.isNotEmpty) cfg['oid'] = oid;
    } else {
      cfg.remove('oid');
      cfg.remove('sensorKey');
    }
    if (!_isInterfaceMode) {
      cfg.remove('ifIndex');
      cfg.remove('ifName');
      return;
    }
    if (_deviceId == null) {
      final index = int.tryParse(_ifIndexCtrl.text.trim());
      if (index != parseIntOrNull(cfg['ifIndex'])) cfg.remove('ifName');
      cfg['ifIndex'] = index;
      return;
    }
    final selected = _interfaceOptions
        .where((i) => _interfaceChoiceKey(i) == _selectedInterfaceKey)
        .firstOrNull;
    if (selected == null) return;
    cfg['ifName'] = selected.name;
    if (selected.ifIndex == null) {
      cfg.remove('ifIndex');
    } else {
      cfg['ifIndex'] = selected.ifIndex;
    }
  }

  static num _limit(TextEditingController ctrl) {
    final value = parseUserDecimal(ctrl.text) ?? 90;
    return value == value.truncateToDouble() ? value.toInt() : value;
  }

  Map<String, dynamic> _buildPayload() {
    final interval = int.tryParse(_intervalCtrl.text.trim());
    if (_isManaged) return <String, dynamic>{'intervalSeconds': ?interval};
    var target = _targetCtrl.text.trim();
    var type = _type;
    if (_isHttp) {
      // O endereço digitado manda: `http://` num monitor HTTPS é HTTP.
      final scheme = Uri.tryParse(target)?.scheme.toLowerCase();
      if (scheme == 'http' || scheme == 'https') {
        type = scheme!;
      } else {
        target = '$type://$target';
      }
    }
    if (type == 'host_resources') target = '';
    return <String, dynamic>{
      'name': _nameCtrl.text.trim(),
      'type': type,
      'target': target,
      'deviceId': _deviceId,
      'probeId': _probeId,
      if (type == 'tcp') 'port': int.tryParse(_portCtrl.text.trim()),
      if (!_usesDeviceInterval) 'intervalSeconds': ?interval,
      'retryCount': int.tryParse(_retryCtrl.text.trim()) ?? 3,
      'enabled': _enabled,
      'isEnabled': _enabled,
      'configuration': _buildConfiguration(type, target),
    };
  }

  Future<void> _submit() async {
    if (_saving) return;
    if (!_formKey.currentState!.validate()) return;
    setState(() {
      _saving = true;
      _error = null;
    });

    final payload = _buildPayload();
    final notifier = ref.read(monitorsProvider.notifier);
    final ok = _isNew
        ? await notifier.createMonitor(payload)
        : await notifier.updateMonitor(widget.existing!.id, payload);

    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop(true);
    } else {
      setState(() {
        _saving = false;
        _error = ref.read(monitorsProvider).error ?? 'Erro ao salvar monitor.';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return Form(
      key: _formKey,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (_isManaged)
            const NestedPanel(
              tone: SemanticTone.info,
              child: Text(
                'Este monitor acompanha o próprio NetMonitor. A central cuida '
                'dele; aqui se muda só o intervalo.',
              ),
            )
          else
            ..._editableFields(ref.watch(monitorsProvider)),
          const SizedBox(height: 12),
          _scheduleFields(),
          if (!_isManaged) ...<Widget>[
            const SizedBox(height: 8),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              value: _enabled,
              onChanged: (v) => setState(() => _enabled = v),
              title: const Text('Monitor ativo'),
              subtitle: _enabled
                  ? null
                  : const Text(
                      'Desativado, não verifica nem avisa, e os alertas '
                      'abertos dele são resolvidos.',
                    ),
            ),
          ],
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
            label: Text(_isNew ? 'Criar monitor' : 'Salvar alterações'),
          ),
        ],
      ),
    );
  }

  Widget _scheduleFields() {
    final interval = TextFormField(
      controller: _intervalCtrl,
      keyboardType: TextInputType.number,
      decoration: InputDecoration(
        labelText: 'Intervalo (s)',
        helperText: _isNew ? 'Vazio usa o padrão das Preferências.' : null,
        helperMaxLines: 2,
      ),
      validator: FormValidators.integerRange(5, 86400),
    );
    if (_isManaged) return interval;
    final retry = TextFormField(
      controller: _retryCtrl,
      keyboardType: TextInputType.number,
      decoration: const InputDecoration(
        labelText: 'Tentativas',
        helperText: 'Repetições antes de dizer que caiu.',
        helperMaxLines: 2,
      ),
      validator: FormValidators.compose(<FormFieldValidator<String>>[
        FormValidators.required('Informe de 0 a $_maxRetries.'),
        FormValidators.integerRange(0, _maxRetries),
      ]),
    );
    if (_usesDeviceInterval) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          retry,
          const SizedBox(height: 8),
          const Text(
            'O SNMP é coletado no intervalo definido no dispositivo, igual para '
            'todas as medidas dele.',
          ),
        ],
      );
    }
    return ResponsiveFieldRow(
      breakpoint: 480,
      children: <Widget>[interval, retry],
    );
  }

  List<Widget> _editableFields(MonitorsState refs) {
    const gap = SizedBox(height: 12);
    final knownType = kMonitorKinds.any((k) => k.$1 == _type);
    return <Widget>[
      TextFormField(
        controller: _nameCtrl,
        decoration: const InputDecoration(labelText: 'Nome do monitor'),
        validator: FormValidators.required('Informe o nome do monitor.'),
      ),
      gap,
      AppDropdownFormField<String>(
        initialValue: _type,
        decoration: const InputDecoration(labelText: 'Tipo de verificação'),
        items: <DropdownMenuItem<String>>[
          for (final (value, label) in kMonitorKinds)
            DropdownMenuItem<String>(value: value, child: Text(label)),
          if (!knownType)
            DropdownMenuItem<String>(
              value: _type,
              child: Text(monitorKindLabel(_type)),
            ),
        ],
        validator: (v) => kMonitorKinds.any((k) => k.$1 == v)
            ? null
            : 'A central não executa este tipo: escolha outro.',
        onChanged: (v) {
          if (v != null && v != _type) _changeType(v);
        },
      ),
      gap,
      _deviceField(refs),
      if (_type != 'host_resources') ...<Widget>[gap, _targetField()],
      if (_type == 'tcp') ...<Widget>[
        gap,
        TextFormField(
          controller: _portCtrl,
          keyboardType: TextInputType.number,
          decoration: const InputDecoration(labelText: 'Porta', hintText: '80'),
          validator: FormValidators.compose(<FormFieldValidator<String>>[
            FormValidators.required('Informe a porta.'),
            FormValidators.port(),
          ]),
        ),
      ],
      if (_isHttp) ...<Widget>[
        gap,
        TextFormField(
          controller: _httpCodesCtrl,
          decoration: InputDecoration(
            labelText: 'Códigos HTTP aceitos',
            helperText:
                'Separe por vírgula. Outro código deixa o monitor em Atenção; '
                'sem resposta, ele fica Fora do ar. Vazio usa '
                '${_defaultHttpCodes.join(', ')}.',
            helperMaxLines: 3,
          ),
          validator: (v) => _parseCodes(v) == null
              ? 'Use códigos de 100 a 599, separados por vírgula.'
              : null,
        ),
      ],
      if (_type == 'dns') ...<Widget>[gap, _dnsFields()],
      if (_type == 'container')
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: _requireHealthy,
          onChanged: (v) => setState(() => _requireHealthy = v),
          title: const Text('Exigir healthcheck saudável'),
          subtitle: const Text(
            'Sem isto, basta o container estar em execução.',
          ),
        ),
      if (_type == 'host_resources') ...<Widget>[gap, _hostLimits()],
      if (_type == 'snmp') ...<Widget>[gap, ..._snmpFields()],
      if (refs.probes.isNotEmpty || _probeId != null) ...<Widget>[
        gap,
        _probeField(refs),
      ],
    ];
  }

  Widget _deviceField(MonitorsState refs) {
    final known = refs.devices.any((d) => d.id == _deviceId);
    return AppDropdownFormField<int?>(
      key: ValueKey<String>('device-$known-$_deviceId'),
      initialValue: _deviceId,
      decoration: const InputDecoration(labelText: 'Dispositivo vinculado'),
      items: <DropdownMenuItem<int?>>[
        const DropdownMenuItem<int?>(value: null, child: Text('Sem vínculo')),
        if (_deviceId != null && !known)
          DropdownMenuItem<int?>(
            value: _deviceId,
            child: Text(
              widget.existing?.deviceName ?? 'Dispositivo #$_deviceId',
            ),
          ),
        for (final d in refs.devices)
          DropdownMenuItem<int?>(
            value: d.id,
            child: Text(
              d.ipAddress != null ? '${d.name} (${d.ipAddress})' : d.name,
            ),
          ),
      ],
      onChanged: _changeDevice,
    );
  }

  Widget _probeField(MonitorsState refs) {
    final known = refs.probes.any((p) => p.id == _probeId);
    return AppDropdownFormField<int?>(
      key: ValueKey<String>('probe-$known-$_probeId'),
      initialValue: _probeId,
      decoration: const InputDecoration(labelText: 'Executar a partir de'),
      items: <DropdownMenuItem<int?>>[
        DropdownMenuItem<int?>(
          value: null,
          child: Text(
            _type == 'container'
                ? 'Docker desta central'
                : 'Central (execução local)',
          ),
        ),
        if (_probeId != null && !known)
          DropdownMenuItem<int?>(
            value: _probeId,
            child: Text(widget.existing?.probeName ?? 'Agente #$_probeId'),
          ),
        for (final p in refs.probes)
          DropdownMenuItem<int?>(value: p.id, child: Text(p.name)),
      ],
      onChanged: (v) => setState(() => _probeId = v),
    );
  }

  Widget _targetField() {
    final (label, hint, check) = switch (_type) {
      'http' || 'https' => (
        'URL de destino',
        '$_type://exemplo.com/health',
        (String? v) {
          final text = (v ?? '').trim();
          return FormValidators.url()(
            text.contains('://') ? text : '$_type://$text',
          );
        },
      ),
      'dns' => (
        'Domínio a consultar',
        'exemplo.com',
        FormValidators.ipOrHost('Informe um domínio válido.'),
      ),
      'container' => ('Nome do container', 'nginx', null),
      _ => ('Alvo (IP ou hostname)', '192.168.1.1', FormValidators.ipOrHost()),
    };
    return TextFormField(
      controller: _targetCtrl,
      decoration: InputDecoration(labelText: label, hintText: hint),
      validator: FormValidators.compose(<FormFieldValidator<String>>[
        FormValidators.required('Informe o alvo do monitor.'),
        ?check,
      ]),
    );
  }

  Widget _dnsFields() => ResponsiveFieldRow(
    breakpoint: 480,
    children: <Widget>[
      TextFormField(
        controller: _dnsServerCtrl,
        decoration: const InputDecoration(
          labelText: 'Servidor DNS (opcional)',
          helperText: 'Vazio usa o DNS da central.',
        ),
        validator: FormValidators.ipOrHost(),
      ),
      AppDropdownFormField<String>(
        initialValue: _recordType,
        decoration: const InputDecoration(labelText: 'Tipo de registro'),
        items: <DropdownMenuItem<String>>[
          for (final t in <String>{..._dnsRecordTypes, _recordType})
            DropdownMenuItem<String>(value: t, child: Text(t)),
        ],
        onChanged: (v) {
          if (v != null) setState(() => _recordType = v);
        },
      ),
    ],
  );

  Widget _hostLimits() {
    Widget field(TextEditingController ctrl, String label) => TextFormField(
      controller: ctrl,
      keyboardType: const TextInputType.numberWithOptions(decimal: true),
      decoration: InputDecoration(labelText: label, suffixText: '%'),
      validator: FormValidators.compose(<FormFieldValidator<String>>[
        FormValidators.required('Informe o limite.'),
        FormValidators.positiveDecimal(max: 100),
      ]),
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        const Text('Avisar quando o uso do servidor passar de:'),
        const SizedBox(height: 8),
        ResponsiveFieldRow(
          breakpoint: 420,
          children: <Widget>[
            field(_cpuMaxCtrl, 'CPU'),
            field(_memoryMaxCtrl, 'Memória'),
            field(_diskMaxCtrl, 'Disco'),
          ],
        ),
      ],
    );
  }

  List<Widget> _snmpFields() {
    final modes = kSnmpModes
        .where((m) => m.$1 != 'sensor' || _deviceId == null || _hasSensorKey)
        .toList(growable: false);
    final known = modes.any((m) => m.$1 == _snmpMode);
    return <Widget>[
      AppDropdownFormField<String>(
        key: ValueKey<String>('snmp-$_snmpMode-${modes.length}'),
        initialValue: _snmpMode,
        decoration: InputDecoration(
          labelText: 'O que medir',
          helperText: _deviceId == null
              ? 'Sem dispositivo, usa SNMP v2c e a comunidade "public".'
              : null,
          helperMaxLines: 2,
        ),
        items: <DropdownMenuItem<String>>[
          for (final (value, label) in modes)
            DropdownMenuItem<String>(value: value, child: Text(label)),
          if (!known)
            DropdownMenuItem<String>(
              value: _snmpMode,
              child: Text('$_snmpMode (sem leitura)'),
            ),
        ],
        validator: (v) => modes.any((m) => m.$1 == v)
            ? null
            : 'A central não lê esta medida: escolha outra.',
        onChanged: (v) {
          if (v != null) setState(() => _snmpMode = v);
        },
      ),
      if (_snmpMode == 'sensor' && _deviceId == null) ...<Widget>[
        const SizedBox(height: 12),
        TextFormField(
          controller: _oidCtrl,
          style: const TextStyle(fontFamily: 'monospace'),
          decoration: const InputDecoration(
            labelText: 'OID SNMP',
            hintText: '1.3.6.1.2.1.1.3.0',
          ),
          validator: (v) =>
              RegExp(r'^\.?\d+(\.\d+)+$').hasMatch((v ?? '').trim())
              ? null
              : 'Informe o OID em números (ex.: 1.3.6.1.2.1.1.3.0).',
        ),
      ],
      if (_isInterfaceMode && _deviceId == null) ...<Widget>[
        const SizedBox(height: 12),
        TextFormField(
          controller: _ifIndexCtrl,
          keyboardType: TextInputType.number,
          decoration: const InputDecoration(
            labelText: 'Índice da interface (ifIndex)',
            helperText: 'Vincule um dispositivo para escolher pelo nome.',
          ),
          validator: FormValidators.compose(<FormFieldValidator<String>>[
            FormValidators.required('Informe o índice da interface.'),
            FormValidators.integerRange(1, 2147483647),
          ]),
        ),
      ],
      if (_isInterfaceMode && _deviceId != null) ...<Widget>[
        const SizedBox(height: 12),
        _interfaceField(_deviceId!),
      ],
    ];
  }

  Widget _interfaceField(int deviceId) {
    final options = _interfaceOptions;
    final selected =
        options.any((i) => _interfaceChoiceKey(i) == _selectedInterfaceKey)
        ? _selectedInterfaceKey
        : null;
    final dropdown = AppDropdownFormField<String?>(
      key: ValueKey<String>('interface-${options.length}-$selected'),
      initialValue: selected,
      decoration: const InputDecoration(labelText: 'Interface'),
      items: <DropdownMenuItem<String?>>[
        const DropdownMenuItem<String?>(
          value: null,
          child: Text('Selecione a interface'),
        ),
        for (final intf in options)
          DropdownMenuItem<String?>(
            value: _interfaceChoiceKey(intf),
            child: Text(intf.name),
          ),
      ],
      validator: (v) => v == null ? 'Escolha a interface.' : null,
      onChanged: (v) => setState(() => _selectedInterfaceKey = v),
    );
    final discover = OutlinedButton.icon(
      onPressed: _loadingIfs
          ? null
          : () => _loadInterfaces(deviceId, scan: true),
      icon: _loadingIfs
          ? const SizedBox(
              width: 16,
              height: 16,
              child: CircularProgressIndicator(strokeWidth: 2),
            )
          : const Icon(Icons.radar, size: 18),
      label: Text(_loadingIfs ? 'Buscando…' : 'Descobrir'),
    );
    final hint =
        _interfacesError ??
        (_interfaces.isEmpty && !_loadingIfs
            ? 'Nenhuma interface conhecida: use "Descobrir" para lê-las por SNMP.'
            : null);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        LayoutBuilder(
          builder: (context, constraints) => constraints.maxWidth < 460
              ? Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    dropdown,
                    const SizedBox(height: 8),
                    discover,
                  ],
                )
              : Row(
                  children: <Widget>[
                    Expanded(child: dropdown),
                    const SizedBox(width: 8),
                    discover,
                  ],
                ),
        ),
        if (hint != null) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            hint,
            style: context.textTheme.bodySmall?.copyWith(
              color: _interfacesError != null
                  ? context.colorScheme.error
                  : context.colorScheme.onSurface,
            ),
          ),
        ],
      ],
    );
  }
}

/// Diálogo de provisionamento rápido de serviços SaaS (`SaasPresetsDialog`).
Future<void> showSaasPresetsSheet(BuildContext context, WidgetRef ref) async {
  await showAdaptiveFormSheet<void>(
    context: context,
    title: 'Serviços SaaS pré-configurados',
    subtitle:
        'Selecione serviços externos para monitorar disponibilidade e latência.',
    maxWidth: 640,
    builder: (_) => const _SaasPresetsBody(),
  );
}

class _SaasPresetsBody extends ConsumerStatefulWidget {
  const _SaasPresetsBody();

  @override
  ConsumerState<_SaasPresetsBody> createState() => _SaasPresetsBodyState();
}

class _SaasPresetsBodyState extends ConsumerState<_SaasPresetsBody> {
  List<SaasPresetItem> _presets = const <SaasPresetItem>[];
  final Set<String> _selected = <String>{};
  String _category = 'Todos';
  bool _loading = true;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final list = await ref.read(monitorsProvider.notifier).fetchSaasPresets();
      if (!mounted) return;
      setState(() {
        _presets = list;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _error = describeError(err);
        _loading = false;
      });
    }
  }

  Future<void> _provision() async {
    if (_selected.isEmpty || _saving) return;
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(monitorsProvider.notifier)
          .provisionSaasPresets(_selected.toList());
      if (!mounted) return;
      Navigator.of(context).pop();
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            '${countNoun(_selected.length, 'serviço adicionado', 'serviços adicionados')} ao monitoramento.',
          ),
        ),
      );
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    if (_loading) {
      return const LoadingStateView(message: 'Carregando catálogo SaaS...');
    }
    if (_presets.isEmpty && _error != null) {
      return ErrorStateView(
        message: _error!,
        onRetry: () {
          setState(() {
            _loading = true;
            _error = null;
          });
          _load();
        },
      );
    }
    final categories = <String>{
      'Todos',
      ..._presets.map((p) => p.category),
    }.toList();
    final filtered = _category == 'Todos'
        ? _presets
        : _presets
              .where((p) => p.category == _category)
              .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (_error != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          const SizedBox(height: 10),
        ],
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: <Widget>[
            for (final cat in categories)
              FilterChip(
                selected: _category == cat,
                label: Text(cat),
                onSelected: (_) => setState(() => _category = cat),
              ),
          ],
        ),
        const SizedBox(height: 12),
        for (final preset in filtered)
          CheckboxListTile(
            contentPadding: EdgeInsets.zero,
            value: preset.provisioned || _selected.contains(preset.id),
            onChanged: preset.provisioned
                ? null
                : (checked) {
                    setState(() {
                      if (checked == true) {
                        _selected.add(preset.id);
                      } else {
                        _selected.remove(preset.id);
                      }
                    });
                  },
            title: Text(
              preset.name,
              style: const TextStyle(fontWeight: FontWeight.w700),
            ),
            subtitle: Text('${preset.category} · ${preset.target}'),
            secondary: preset.provisioned
                ? const SemanticChip(
                    label: 'Ativo',
                    tone: SemanticTone.success,
                    compact: true,
                  )
                : null,
          ),
        const SizedBox(height: 16),
        FilledButton.icon(
          onPressed: _selected.isEmpty || _saving ? null : _provision,
          icon: _saving
              ? const SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.cloud_done_outlined),
          label: Text('Provisionar (${_selected.length})'),
        ),
      ],
    );
  }
}
