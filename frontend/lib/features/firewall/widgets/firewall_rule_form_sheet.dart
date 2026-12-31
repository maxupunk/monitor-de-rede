import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Formulário completo de regra canônica (Modo Avançado — UX §5.2).
Future<FirewallRule?> showFirewallRuleFormSheet({
  required BuildContext context,
  FirewallRule? initial,
  required List<FirewallZone> zones,
  required DriverCapabilities capabilities,
}) {
  return showAdaptiveFormSheet<FirewallRule>(
    context: context,
    title: initial == null ? 'Nova regra de firewall' : 'Editar regra',
    subtitle: 'Modelo canônico traduzido automaticamente pelo driver do alvo.',
    maxWidth: 720,
    builder: (_) => _FirewallRuleFormBody(
      initial: initial,
      zones: zones,
      capabilities: capabilities,
    ),
  );
}

class _FirewallRuleFormBody extends StatefulWidget {
  const _FirewallRuleFormBody({
    this.initial,
    required this.zones,
    required this.capabilities,
  });

  final FirewallRule? initial;
  final List<FirewallZone> zones;
  final DriverCapabilities capabilities;

  @override
  State<_FirewallRuleFormBody> createState() => _FirewallRuleFormBodyState();
}

class _FirewallRuleFormBodyState extends State<_FirewallRuleFormBody> {
  late final TextEditingController _nameCtrl;
  late final TextEditingController _priorityCtrl;
  late final TextEditingController _srcCtrl;
  late final TextEditingController _destCtrl;
  late final TextEditingController _portsCtrl;
  late final TextEditingController _icmpCtrl;
  late final TextEditingController _rateCtrl;
  late String _direction;
  late String _family;
  late String _action;
  late String _proto;
  String? _srcZone;
  String? _destZone;
  bool _srcNegate = false;
  bool _destNegate = false;
  bool _logEnabled = false;
  bool _enabled = true;
  String? _validationError;

  @override
  void initState() {
    super.initState();
    final r = widget.initial;
    _nameCtrl = TextEditingController(text: r?.name ?? '');
    _priorityCtrl = TextEditingController(text: '${r?.priority ?? 100}');
    _srcCtrl = TextEditingController(
      text: r?.src.entries.map((e) => e.value).join(', ') ?? '',
    );
    _destCtrl = TextEditingController(
      text: r?.dest.entries.map((e) => e.value).join(', ') ?? '',
    );
    _portsCtrl = TextEditingController(text: r?.service.ports.join(', ') ?? '');
    _icmpCtrl = TextEditingController(
      text: r?.service.icmpTypes.join(', ') ?? '',
    );
    _rateCtrl = TextEditingController(
      text: r?.rateLimit != null ? '${r!.rateLimit!.rate}' : '',
    );
    _direction = r?.direction ?? 'input';
    _family = r?.family ?? 'any';
    _action = r?.action ?? 'accept';
    _proto = r?.service.proto ?? 'tcp';
    _srcZone = r?.srcZone;
    _destZone = r?.destZone;
    _srcNegate = r?.src.negate ?? false;
    _destNegate = r?.dest.negate ?? false;
    _logEnabled = r?.log.enabled ?? false;
    _enabled = r?.enabled ?? true;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _priorityCtrl.dispose();
    _srcCtrl.dispose();
    _destCtrl.dispose();
    _portsCtrl.dispose();
    _icmpCtrl.dispose();
    _rateCtrl.dispose();
    super.dispose();
  }

  List<FirewallAddressEntry> _parseEntries(String raw) {
    final out = <FirewallAddressEntry>[];
    for (final token in raw.split(',')) {
      final v = token.trim();
      if (v.isEmpty) continue;
      final isMac = RegExp(r'^([0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}$').hasMatch(v);
      final isCountry = RegExp(r'^[A-Za-z]{2}$').hasMatch(v);
      final kind = isMac
          ? 'mac'
          : isCountry
          ? 'country'
          : v.contains('/')
          ? 'cidr'
          : v.contains('-')
          ? 'range'
          : 'ip';
      out.add(
        FirewallAddressEntry(
          kind: kind,
          value: isCountry ? v.toUpperCase() : v,
        ),
      );
    }
    return out;
  }

  void _save() {
    final name = _nameCtrl.text.trim();
    if (name.isEmpty) {
      setState(() => _validationError = 'Informe um nome para a regra.');
      return;
    }
    final srcEntries = _parseEntries(_srcCtrl.text);
    final destEntries = _parseEntries(_destCtrl.text);
    if (_direction == 'output' &&
        (srcEntries.any((e) => e.kind == 'mac') ||
            destEntries.any((e) => e.kind == 'mac'))) {
      setState(
        () => _validationError =
            'Filtro por endereço MAC não é suportado na direção Saída (unsupported_mac_in_output).',
      );
      return;
    }
    if (!widget.capabilities.supportsIpv6 && _family == 'ipv6') {
      setState(
        () => _validationError =
            'IPv6 está desativado ou não é suportado neste alvo.',
      );
      return;
    }

    final ports = _portsCtrl.text
        .split(',')
        .map((p) => p.trim())
        .where((p) => p.isNotEmpty)
        .toList(growable: false);
    final icmpTypes = _icmpCtrl.text
        .split(',')
        .map((p) => p.trim())
        .where((p) => p.isNotEmpty)
        .toList(growable: false);
    final rateNum = parseIntOrNull(_rateCtrl.text);

    final result = FirewallRule(
      id: widget.initial?.id ?? generateFirewallUuidV4(),
      name: name,
      enabled: _enabled,
      priority: parseIntOrNull(_priorityCtrl.text) ?? 100,
      direction: _direction,
      family: _family,
      srcZone: _srcZone,
      destZone: _destZone,
      src: FirewallAddressMatch(negate: _srcNegate, entries: srcEntries),
      dest: FirewallAddressMatch(negate: _destNegate, entries: destEntries),
      service: FirewallServiceMatch(
        proto: _proto,
        ports: ports,
        icmpTypes: icmpTypes,
      ),
      action: _action,
      rateLimit: rateNum != null && rateNum > 0
          ? FirewallRateLimit(rate: rateNum, unit: 'minute')
          : null,
      log: FirewallRuleLogConfig(enabled: _logEnabled, rateLimitPerMin: 30),
      origin: widget.initial?.origin ?? 'manual',
    );
    Navigator.of(context).pop(result);
  }

  @override
  Widget build(BuildContext context) {
    final zoneIds = <String?>[
      null,
      ...<String>{'wan', 'lan', 'dmz', 'vpn', ...widget.zones.map((z) => z.id)},
    ];
    final safeSrcZone = zoneIds.contains(_srcZone) ? _srcZone : null;
    final safeDestZone = zoneIds.contains(_destZone) ? _destZone : null;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (_validationError != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_validationError!)),
          const SizedBox(height: 10),
        ],
        ResponsiveFieldRow(
          children: <Widget>[
            TextField(
              controller: _nameCtrl,
              decoration: const InputDecoration(labelText: 'Nome da regra'),
            ),
            TextField(
              controller: _priorityCtrl,
              keyboardType: TextInputType.number,
              decoration: const InputDecoration(
                labelText: 'Prioridade (menor executa antes)',
              ),
            ),
          ],
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            AppDropdownFormField<String>(
              key: ValueKey<String>(_direction),
              initialValue: _direction,
              decoration: const InputDecoration(labelText: 'Direção'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(
                  value: 'input',
                  child: Text('INPUT (Entrada)'),
                ),
                DropdownMenuItem(
                  value: 'forward',
                  child: Text('FORWARD (Encaminhamento)'),
                ),
                DropdownMenuItem(
                  value: 'output',
                  child: Text('OUTPUT (Saída)'),
                ),
              ],
              onChanged: (v) {
                if (v != null) setState(() => _direction = v);
              },
            ),
            AppDropdownFormField<String>(
              key: ValueKey<String>(_action),
              initialValue: _action,
              decoration: const InputDecoration(labelText: 'Ação'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(
                  value: 'accept',
                  child: Text('ACCEPT (Permitir)'),
                ),
                DropdownMenuItem(value: 'drop', child: Text('DROP (Bloquear)')),
                DropdownMenuItem(
                  value: 'reject',
                  child: Text('REJECT (Rejeitar)'),
                ),
              ],
              onChanged: (v) {
                if (v != null) setState(() => _action = v);
              },
            ),
            Builder(
              builder: (context) {
                final allowIpv6Option =
                    widget.capabilities.supportsIpv6 || _family == 'ipv6';
                final validFamilies = <String>[
                  'any',
                  'ipv4',
                  if (allowIpv6Option) 'ipv6',
                ];
                final safeFamily = validFamilies.contains(_family)
                    ? _family
                    : 'any';
                return AppDropdownFormField<String>(
                  key: ValueKey<String>(safeFamily),
                  initialValue: safeFamily,
                  decoration: const InputDecoration(labelText: 'Família IP'),
                  items: <DropdownMenuItem<String>>[
                    const DropdownMenuItem(
                      value: 'any',
                      child: Text('IPv4 + IPv6 (Qualquer)'),
                    ),
                    const DropdownMenuItem(value: 'ipv4', child: Text('IPv4')),
                    if (allowIpv6Option)
                      DropdownMenuItem(
                        value: 'ipv6',
                        child: Text(
                          widget.capabilities.supportsIpv6
                              ? 'IPv6'
                              : 'IPv6 (indisponível)',
                        ),
                      ),
                  ],
                  onChanged: (v) {
                    if (v != null) setState(() => _family = v);
                  },
                );
              },
            ),
          ],
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            AppDropdownFormField<String?>(
              key: ValueKey<String?>('src-$safeSrcZone'),
              initialValue: safeSrcZone,
              decoration: const InputDecoration(labelText: 'Zona de origem'),
              items: zoneIds
                  .map(
                    (z) => DropdownMenuItem<String?>(
                      value: z,
                      child: Text(
                        z == null ? 'Qualquer zona' : z.toUpperCase(),
                      ),
                    ),
                  )
                  .toList(growable: false),
              onChanged: (v) => setState(() => _srcZone = v),
            ),
            AppDropdownFormField<String?>(
              key: ValueKey<String?>('dst-$safeDestZone'),
              initialValue: safeDestZone,
              decoration: const InputDecoration(labelText: 'Zona de destino'),
              items: zoneIds
                  .map(
                    (z) => DropdownMenuItem<String?>(
                      value: z,
                      child: Text(
                        z == null ? 'Qualquer zona' : z.toUpperCase(),
                      ),
                    ),
                  )
                  .toList(growable: false),
              onChanged: (v) => setState(() => _destZone = v),
            ),
          ],
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            TextField(
              controller: _srcCtrl,
              decoration: const InputDecoration(
                labelText: 'Endereços de origem (vírgula)',
                hintText: 'IP, CIDR, MAC ou ISO-2',
              ),
            ),
            TextField(
              controller: _destCtrl,
              decoration: const InputDecoration(
                labelText: 'Endereços de destino (vírgula)',
                hintText: 'IP, CIDR ou ISO-2',
              ),
            ),
          ],
        ),
        const SizedBox(height: 6),
        Wrap(
          spacing: 12,
          children: <Widget>[
            FilterChip(
              label: const Text('Negar origem (!)'),
              selected: _srcNegate,
              onSelected: (v) => setState(() => _srcNegate = v),
            ),
            FilterChip(
              label: const Text('Negar destino (!)'),
              selected: _destNegate,
              onSelected: (v) => setState(() => _destNegate = v),
            ),
            FilterChip(
              label: const Text('Registrar log (NM_FW)'),
              selected: _logEnabled,
              onSelected: (v) => setState(() => _logEnabled = v),
            ),
            FilterChip(
              label: const Text('Regra ativa'),
              selected: _enabled,
              onSelected: (v) => setState(() => _enabled = v),
            ),
          ],
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            AppDropdownFormField<String>(
              key: ValueKey<String>(_proto),
              initialValue: _proto,
              decoration: const InputDecoration(labelText: 'Protocolo'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(value: 'any', child: Text('Qualquer')),
                DropdownMenuItem(value: 'tcp', child: Text('TCP')),
                DropdownMenuItem(value: 'udp', child: Text('UDP')),
                DropdownMenuItem(value: 'tcp_udp', child: Text('TCP + UDP')),
                DropdownMenuItem(value: 'icmp', child: Text('ICMP')),
                DropdownMenuItem(value: 'icmpv6', child: Text('ICMPv6')),
              ],
              onChanged: (v) {
                if (v != null) setState(() => _proto = v);
              },
            ),
            TextField(
              controller: _portsCtrl,
              decoration: const InputDecoration(
                labelText: 'Portas (vírgula / faixa)',
                hintText: 'Ex.: 80, 443, 8000-8010',
              ),
            ),
            TextField(
              controller: _icmpCtrl,
              decoration: const InputDecoration(
                labelText: 'Tipos ICMP (opcional)',
                hintText: 'Ex.: echo-request',
              ),
            ),
          ],
        ),
        if (widget.capabilities.supportsRateLimit) ...<Widget>[
          const SizedBox(height: 10),
          TextField(
            controller: _rateCtrl,
            keyboardType: TextInputType.number,
            decoration: const InputDecoration(
              labelText: 'Limite de taxa (req/min, opcional)',
              hintText: 'Ex.: 30',
            ),
          ),
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton.icon(
              onPressed: _save,
              icon: const Icon(Icons.check, size: 18),
              label: const Text('Salvar no rascunho'),
            ),
          ],
        ),
      ],
    );
  }
}
