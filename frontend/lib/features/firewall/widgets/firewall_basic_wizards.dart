import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

String _newRuleId(String _) => generateFirewallUuidV4();

/// Assistente 1 (Modo Básico): Liberar porta / serviço.
Future<FirewallRule?> showAllowPortWizardSheet({
  required BuildContext context,
  required List<FirewallZone> zones,
  String? presetService,
  String? initialPort,
  String? initialProto,
}) {
  return showAdaptiveFormSheet<FirewallRule>(
    context: context,
    title: 'Liberar porta ou serviço',
    subtitle:
        'Cria uma regra legível no rascunho — nada muda até você aplicar.',
    maxWidth: 600,
    builder: (_) => _AllowPortWizardBody(
      zones: zones,
      presetService: presetService,
      initialPort: initialPort,
      initialProto: initialProto,
    ),
  );
}

class _AllowPortWizardBody extends StatefulWidget {
  const _AllowPortWizardBody({
    required this.zones,
    this.presetService,
    this.initialPort,
    this.initialProto,
  });

  final List<FirewallZone> zones;
  final String? presetService;
  final String? initialPort;
  final String? initialProto;

  @override
  State<_AllowPortWizardBody> createState() => _AllowPortWizardBodyState();
}

class _AllowPortWizardBodyState extends State<_AllowPortWizardBody> {
  static const List<(String, String, String, String)> _commonServices =
      <(String, String, String, String)>[
        ('https', 'HTTPS (443)', 'tcp', '443'),
        ('http', 'HTTP (80)', 'tcp', '80'),
        ('ssh', 'SSH (22)', 'tcp', '22'),
        ('dns', 'DNS (53)', 'udp', '53'),
        ('wireguard', 'WireGuard (51820)', 'udp', '51820'),
        ('vpn-icmp', 'Ping VPN (ICMP)', 'icmp', ''),
        ('postgres', 'PostgreSQL (5432)', 'tcp', '5432'),
        ('custom', 'Personalizado', 'tcp', ''),
      ];

  String _serviceKey = 'https';
  String _proto = 'tcp';
  final TextEditingController _portsCtrl = TextEditingController(text: '443');
  String _sourceScope = 'any';
  final TextEditingController _customSourceCtrl = TextEditingController();
  bool _enableRateLimit = false;
  bool _enableLog = false;
  int? _expireHours;

  @override
  void initState() {
    super.initState();
    if (widget.presetService == 'allow-vpn-icmp') {
      _serviceKey = 'vpn-icmp';
      _proto = 'icmp';
      _portsCtrl.text = '';
      _sourceScope = 'vpn';
      return;
    }
    final rawPort = widget.initialPort?.trim() ?? '';
    final rawProto = widget.initialProto?.trim().toLowerCase() ?? '';
    if (rawPort.isNotEmpty ||
        rawProto.isNotEmpty ||
        widget.presetService == 'allow-port') {
      final normalizedProto =
          const <String>{'tcp', 'udp', 'tcp_udp', 'icmp'}.contains(rawProto)
          ? rawProto
          : 'tcp';
      final matched = _commonServices
          .where(
            (s) =>
                s.$1 != 'custom' && s.$3 == normalizedProto && s.$4 == rawPort,
          )
          .firstOrNull;
      if (matched != null) {
        _serviceKey = matched.$1;
        _proto = matched.$3;
        _portsCtrl.text = matched.$4;
      } else {
        _serviceKey = 'custom';
        _proto = normalizedProto;
        _portsCtrl.text = normalizedProto == 'icmp' ? '' : rawPort;
      }
    }
  }

  @override
  void dispose() {
    _portsCtrl.dispose();
    _customSourceCtrl.dispose();
    super.dispose();
  }

  void _selectService(String key) {
    final found = _commonServices.firstWhere(
      (s) => s.$1 == key,
      orElse: () => _commonServices.last,
    );
    setState(() {
      _serviceKey = key;
      _proto = found.$3;
      if (key != 'custom') _portsCtrl.text = found.$4;
    });
  }

  String? _resolveZoneId(String roleOrId) {
    final target = roleOrId.toLowerCase();
    for (final z in widget.zones) {
      if (z.role.toLowerCase() == target) return z.id;
    }
    for (final z in widget.zones) {
      if (z.id.toLowerCase() == target) return z.id;
    }
    return null;
  }

  FirewallRule _buildPreviewRule() {
    final ports = splitPortSpecList(_portsCtrl.text);
    final srcZone = switch (_sourceScope) {
      'lan' => _resolveZoneId('lan'),
      'vpn' => _resolveZoneId('vpn'),
      'any' => null,
      _ => null,
    };
    final srcEntries = _sourceScope == 'custom'
        ? parseFirewallAddressEntries(_customSourceCtrl.text)
        : const <FirewallAddressEntry>[];
    final expiresAt = _expireHours != null
        ? DateTime.now()
              .toUtc()
              .add(Duration(hours: _expireHours!))
              .toIso8601String()
        : null;
    final label = _commonServices
        .firstWhere(
          (s) => s.$1 == _serviceKey,
          orElse: () => _commonServices.last,
        )
        .$2;
    final ruleName = _serviceKey == 'custom'
        ? 'Permitir ${ports.join(', ')}/${_proto.toUpperCase()}'
        : 'Permitir $label';

    return FirewallRule(
      id: _newRuleId('wiz-allow'),
      name: ruleName,
      priority: 100,
      direction: 'input',
      srcZone: srcZone,
      src: FirewallAddressMatch(entries: srcEntries),
      service: FirewallServiceMatch(
        proto: _proto,
        ports: _proto == 'icmp' ? const <String>[] : ports,
        icmpTypes: _proto == 'icmp'
            ? const <String>['echo-request']
            : const <String>[],
      ),
      action: 'accept',
      rateLimit: _enableRateLimit
          ? const FirewallRateLimit(rate: 30, unit: 'minute', burst: 10)
          : null,
      log: FirewallRuleLogConfig(enabled: _enableLog, rateLimitPerMin: 30),
      expiresAt: expiresAt,
      origin: 'wizard',
      wizardTemplate: 'allow-port',
    );
  }

  @override
  Widget build(BuildContext context) {
    final preview = _buildPreviewRule();
    final ports = splitPortSpecList(_portsCtrl.text);
    final invalidPorts = _proto == 'icmp'
        ? const <String>[]
        : findInvalidPortSpecs(ports);
    final portError = invalidPorts.isNotEmpty
        ? 'Porta inválida: ${invalidPorts.join(', ')}. Use 1–65535 ou faixa (ex.: 8000-8010).'
        : null;
    final customEntries = _sourceScope == 'custom'
        ? parseFirewallAddressEntries(_customSourceCtrl.text)
        : const <FirewallAddressEntry>[];
    final customSourceValid =
        _sourceScope != 'custom' || customEntries.isNotEmpty;
    final canSubmit =
        (_proto == 'icmp' || (ports.isNotEmpty && invalidPorts.isEmpty)) &&
        customSourceValid;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Text(
          '1. Qual serviço deseja liberar?',
          style: context.textTheme.labelLarge?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 8),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            for (final svc in _commonServices)
              ChoiceChip(
                label: Text(svc.$2),
                selected: _serviceKey == svc.$1,
                onSelected: (_) => _selectService(svc.$1),
              ),
          ],
        ),
        if (_serviceKey == 'custom') ...<Widget>[
          const SizedBox(height: 10),
          ResponsiveFieldRow(
            children: <Widget>[
              AppDropdownFormField<String>(
                key: ValueKey<String>(_proto),
                initialValue: _proto,
                decoration: const InputDecoration(labelText: 'Protocolo'),
                items: const <DropdownMenuItem<String>>[
                  DropdownMenuItem(value: 'tcp', child: Text('TCP')),
                  DropdownMenuItem(value: 'udp', child: Text('UDP')),
                  DropdownMenuItem(value: 'tcp_udp', child: Text('TCP + UDP')),
                  DropdownMenuItem(value: 'icmp', child: Text('ICMP')),
                ],
                onChanged: (v) {
                  if (v != null) setState(() => _proto = v);
                },
              ),
              TextField(
                controller: _portsCtrl,
                onChanged: (_) => setState(() {}),
                decoration: InputDecoration(
                  labelText: 'Porta ou faixa',
                  hintText: 'Ex.: 8080 ou 8000-8010',
                  errorText: portError,
                ),
              ),
            ],
          ),
        ],
        const SizedBox(height: 14),
        Text(
          '2. De onde pode acessar?',
          style: context.textTheme.labelLarge?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 8),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            ChoiceChip(
              label: const Text('Qualquer lugar (Internet)'),
              selected: _sourceScope == 'any',
              onSelected: (_) => setState(() => _sourceScope = 'any'),
            ),
            ChoiceChip(
              label: const Text('Minha rede local (LAN)'),
              selected: _sourceScope == 'lan',
              onSelected: (_) => setState(() => _sourceScope = 'lan'),
            ),
            ChoiceChip(
              label: const Text('Apenas VPN'),
              selected: _sourceScope == 'vpn',
              onSelected: (_) => setState(() => _sourceScope = 'vpn'),
            ),
            ChoiceChip(
              label: const Text('IP / faixa específica'),
              selected: _sourceScope == 'custom',
              onSelected: (_) => setState(() => _sourceScope = 'custom'),
            ),
          ],
        ),
        if (_sourceScope == 'custom') ...<Widget>[
          const SizedBox(height: 8),
          TextField(
            controller: _customSourceCtrl,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(
              labelText: 'IP ou faixa CIDR de origem',
              hintText: 'Ex.: 203.0.113.10, 10.0.0.0/24',
              helperText:
                  'Obrigatório: informe um ou mais IPs, CIDRs ou faixas separados por vírgula.',
            ),
          ),
        ],
        const SizedBox(height: 10),
        SwitchListTile(
          value: _enableRateLimit,
          onChanged: (v) => setState(() => _enableRateLimit = v),
          contentPadding: EdgeInsets.zero,
          dense: true,
          title: const Text('Limitar rajadas (proteção contra força bruta)'),
        ),
        SwitchListTile(
          value: _enableLog,
          onChanged: (v) => setState(() => _enableLog = v),
          contentPadding: EdgeInsets.zero,
          dense: true,
          title: const Text('Registrar acessos no log'),
        ),
        AppDropdownFormField<int?>(
          key: ValueKey<int?>(_expireHours),
          initialValue: _expireHours,
          decoration: const InputDecoration(labelText: 'Validade da regra'),
          items: const <DropdownMenuItem<int?>>[
            DropdownMenuItem<int?>(value: null, child: Text('Permanente')),
            DropdownMenuItem<int?>(
              value: 2,
              child: Text('Temporária · 2 horas'),
            ),
            DropdownMenuItem<int?>(
              value: 24,
              child: Text('Temporária · 24 horas'),
            ),
          ],
          onChanged: (v) => setState(() => _expireHours = v),
        ),
        const SizedBox(height: 12),
        NestedPanel(
          tone: SemanticTone.info,
          child: Text(
            'Resumo: ${describeFirewallRule(preview)}',
            style: context.textTheme.bodySmall?.copyWith(
              fontWeight: FontWeight.w700,
              color: context.semanticColors.onInfoContainer,
            ),
          ),
        ),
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
              onPressed: canSubmit
                  ? () => Navigator.of(context).pop(preview)
                  : null,
              icon: const Icon(Icons.add, size: 18),
              label: const Text('Adicionar ao rascunho'),
            ),
          ],
        ),
      ],
    );
  }
}

/// Resultado do assistente de bloqueio: pode gerar uma regra de rascunho ou pedir quick-block O(1).
@immutable
class BlockWizardOutcome {
  const BlockWizardOutcome({
    this.draftRule,
    this.quickBlockCidr,
    this.quickBlockDirection = 'ingress',
    this.quickBlockTtlSecs,
  });

  final FirewallRule? draftRule;
  final String? quickBlockCidr;
  final String quickBlockDirection;
  final int? quickBlockTtlSecs;
}

/// Assistente 2 (Modo Básico): Bloquear IP, faixa ou país.
Future<BlockWizardOutcome?> showBlockIpOrCountryWizardSheet({
  required BuildContext context,
  required DriverCapabilities capabilities,
}) {
  return showAdaptiveFormSheet<BlockWizardOutcome>(
    context: context,
    title: 'Bloquear IP, faixa ou país',
    subtitle: 'Bloqueio rápido O(1) ou regra persistente no rascunho.',
    maxWidth: 580,
    builder: (_) => _BlockWizardBody(capabilities: capabilities),
  );
}

class _BlockWizardBody extends StatefulWidget {
  const _BlockWizardBody({required this.capabilities});

  final DriverCapabilities capabilities;

  @override
  State<_BlockWizardBody> createState() => _BlockWizardBodyState();
}

class _BlockWizardBodyState extends State<_BlockWizardBody> {
  String _matchKind = 'ip';
  String _direction = 'ingress';
  int? _ttlSecs = 86400;
  bool _useQuickBlock = true;
  final TextEditingController _valueCtrl = TextEditingController();

  @override
  void dispose() {
    _valueCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final canCountry = widget.capabilities.supportsGeoipCountry;
    final canQuick =
        _matchKind == 'ip' && widget.capabilities.supportsDynamicQuickBlock;
    final rawVal = _valueCtrl.text.trim();
    final parsedEntries = _matchKind == 'country'
        ? (rawVal.isEmpty
              ? const <FirewallAddressEntry>[]
              : <FirewallAddressEntry>[
                  FirewallAddressEntry(
                    kind: 'country',
                    value: rawVal.toUpperCase(),
                  ),
                ])
        : parseFirewallAddressEntries(rawVal);
    final canBlock = parsedEntries.isNotEmpty;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        SegmentedButton<String>(
          showSelectedIcon: false,
          selected: <String>{_matchKind},
          onSelectionChanged: (sel) => setState(() => _matchKind = sel.first),
          segments: <ButtonSegment<String>>[
            const ButtonSegment<String>(
              value: 'ip',
              label: Text('IP ou faixa CIDR'),
              icon: Icon(Icons.lan_outlined, size: 16),
            ),
            ButtonSegment<String>(
              value: 'country',
              enabled: canCountry,
              label: const Text('País (GeoIP)'),
              icon: const Icon(Icons.public_outlined, size: 16),
            ),
          ],
        ),
        if (!canCountry) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Bloqueio por país indisponível neste alvo (base GeoIP desabilitada ou não suportada). Use IP/CIDR.',
              style: context.textTheme.bodySmall,
            ),
          ),
        ],
        const SizedBox(height: 12),
        TextField(
          controller: _valueCtrl,
          onChanged: (_) => setState(() {}),
          decoration: InputDecoration(
            labelText: _matchKind == 'ip'
                ? 'IP ou faixa CIDR'
                : 'Código ISO-2 do país',
            hintText: _matchKind == 'ip'
                ? 'Ex.: 185.220.101.4 ou 185.220.101.0/24'
                : 'Ex.: RU, CN, KP',
          ),
        ),
        const SizedBox(height: 12),
        SegmentedButton<String>(
          showSelectedIcon: false,
          selected: <String>{_direction},
          onSelectionChanged: (sel) => setState(() => _direction = sel.first),
          segments: const <ButtonSegment<String>>[
            ButtonSegment<String>(value: 'ingress', label: Text('Entrada')),
            ButtonSegment<String>(value: 'egress', label: Text('Saída')),
          ],
        ),
        const SizedBox(height: 12),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            for (final (secs, label) in const <(int?, String)>[
              (3600, '1 hora'),
              (86400, '24 horas'),
              (604800, '7 dias'),
              (null, 'Permanente'),
            ])
              ChoiceChip(
                label: Text(label),
                selected: _ttlSecs == secs,
                onSelected: (_) => setState(() => _ttlSecs = secs),
              ),
          ],
        ),
        if (canQuick) ...<Widget>[
          const SizedBox(height: 10),
          SwitchListTile(
            value: _useQuickBlock,
            onChanged: (v) => setState(() => _useQuickBlock = v),
            contentPadding: EdgeInsets.zero,
            dense: true,
            title: const Text('Bloqueio rápido imediato (O(1))'),
            subtitle: const Text(
              'Aplica na hora sem recompilar o ruleset e aparece em Zonas e objetos → Bloqueios rápidos.',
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
              onPressed: !canBlock
                  ? null
                  : () {
                      if (canQuick && _useQuickBlock) {
                        Navigator.of(context).pop(
                          BlockWizardOutcome(
                            quickBlockCidr: rawVal,
                            quickBlockDirection: _direction,
                            quickBlockTtlSecs: _ttlSecs,
                          ),
                        );
                        return;
                      }
                      final isIngress = _direction == 'ingress';
                      final expiresAt = _ttlSecs != null
                          ? DateTime.now()
                                .toUtc()
                                .add(Duration(seconds: _ttlSecs!))
                                .toIso8601String()
                          : null;
                      Navigator.of(context).pop(
                        BlockWizardOutcome(
                          draftRule: FirewallRule(
                            id: _newRuleId('wiz-block'),
                            name:
                                'Bloquear ${parsedEntries.map((e) => e.value).join(', ')}',
                            priority: 60,
                            direction: isIngress ? 'input' : 'output',
                            src: isIngress
                                ? FirewallAddressMatch(entries: parsedEntries)
                                : const FirewallAddressMatch(),
                            dest: isIngress
                                ? const FirewallAddressMatch()
                                : FirewallAddressMatch(entries: parsedEntries),
                            action: 'drop',
                            log: const FirewallRuleLogConfig(
                              enabled: true,
                              rateLimitPerMin: 30,
                            ),
                            expiresAt: expiresAt,
                            origin: 'wizard',
                            wizardTemplate: 'block-ip-country',
                          ),
                        ),
                      );
                    },
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.error,
                foregroundColor: context.semanticColors.onError,
              ),
              icon: const Icon(Icons.block, size: 18),
              label: Text(
                canQuick && _useQuickBlock
                    ? 'Bloquear imediatamente'
                    : 'Adicionar ao rascunho',
              ),
            ),
          ],
        ),
      ],
    );
  }
}

/// Assistente 3 (Modo Básico): Redirecionar porta (Port Forward / NAT).
Future<FirewallNatRule?> showPortForwardWizardSheet({
  required BuildContext context,
  required DriverCapabilities capabilities,
  required List<FirewallZone> zones,
}) {
  return showAdaptiveFormSheet<FirewallNatRule>(
    context: context,
    title: 'Redirecionar porta (Port Forward)',
    subtitle: 'Encaminha conexões externas da WAN para um equipamento interno.',
    maxWidth: 580,
    builder: (_) =>
        _PortForwardWizardBody(capabilities: capabilities, zones: zones),
  );
}

class _PortForwardWizardBody extends StatefulWidget {
  const _PortForwardWizardBody({
    required this.capabilities,
    required this.zones,
  });

  final DriverCapabilities capabilities;
  final List<FirewallZone> zones;

  @override
  State<_PortForwardWizardBody> createState() => _PortForwardWizardBodyState();
}

class _PortForwardWizardBodyState extends State<_PortForwardWizardBody> {
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _extPortCtrl = TextEditingController();
  final TextEditingController _intIpCtrl = TextEditingController();
  final TextEditingController _intPortCtrl = TextEditingController();
  String _proto = 'tcp';
  String _destZone = 'lan';
  bool _reflection = false;
  bool _intPortManuallyEdited = false;

  @override
  void initState() {
    super.initState();
    final lanZone = widget.zones
        .where((z) => z.role == 'lan' || z.id == 'lan')
        .firstOrNull;
    if (lanZone != null) _destZone = lanZone.id;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _extPortCtrl.dispose();
    _intIpCtrl.dispose();
    _intPortCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final zoneItems = <String>{
      'lan',
      'dmz',
      ...widget.zones.map((z) => z.id),
    }.toList(growable: false);
    final resolvedDestZone = zoneItems.contains(_destZone)
        ? _destZone
        : zoneItems.first;
    final ext = _extPortCtrl.text.trim();
    final intPortRaw = _intPortCtrl.text.trim();
    final extValid = ext.isNotEmpty && isValidPortSpec(ext);
    final intValid = intPortRaw.isEmpty || isValidPortSpec(intPortRaw);
    final extError = ext.isNotEmpty && !extValid
        ? 'Porta inválida. Use 1–65535 ou faixa (ex.: 8000-8010).'
        : null;
    final intError = !intValid
        ? 'Porta inválida. Use 1–65535 ou faixa (ex.: 8000-8010).'
        : null;
    final canSave = extValid && intValid && _intIpCtrl.text.trim().isNotEmpty;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        TextField(
          controller: _nameCtrl,
          decoration: const InputDecoration(
            labelText: 'Nome amigável (opcional)',
            hintText: 'Ex.: Proxy HTTPS interno',
          ),
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            TextField(
              controller: _extPortCtrl,
              onChanged: (v) {
                if (!_intPortManuallyEdited) _intPortCtrl.text = v;
                setState(() {});
              },
              decoration: InputDecoration(
                labelText: 'Porta externa (WAN)',
                hintText: 'Ex.: 443',
                errorText: extError,
              ),
            ),
            AppDropdownFormField<String>(
              key: ValueKey<String>(_proto),
              initialValue: _proto,
              decoration: const InputDecoration(labelText: 'Protocolo'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(value: 'tcp', child: Text('TCP')),
                DropdownMenuItem(value: 'udp', child: Text('UDP')),
                DropdownMenuItem(value: 'tcp_udp', child: Text('TCP + UDP')),
              ],
              onChanged: (v) {
                if (v != null) setState(() => _proto = v);
              },
            ),
          ],
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            TextField(
              controller: _intIpCtrl,
              onChanged: (_) => setState(() {}),
              decoration: const InputDecoration(
                labelText: 'IP interno de destino',
                hintText: 'Ex.: 192.168.1.20',
              ),
            ),
            TextField(
              controller: _intPortCtrl,
              onChanged: (v) {
                _intPortManuallyEdited = v.trim().isNotEmpty;
                setState(() {});
              },
              decoration: InputDecoration(
                labelText: 'Porta interna',
                hintText: 'Ex.: 8443',
                errorText: intError,
              ),
            ),
          ],
        ),
        const SizedBox(height: 10),
        AppDropdownFormField<String>(
          key: ValueKey<String>(resolvedDestZone),
          initialValue: resolvedDestZone,
          decoration: const InputDecoration(
            labelText: 'Zona de destino (destZone)',
          ),
          items: zoneItems
              .map(
                (z) => DropdownMenuItem<String>(
                  value: z,
                  child: Text(z.toUpperCase()),
                ),
              )
              .toList(growable: false),
          onChanged: (v) {
            if (v != null) setState(() => _destZone = v);
          },
        ),
        const SizedBox(height: 8),
        SwitchListTile(
          value: _reflection,
          onChanged: (v) => setState(() => _reflection = v),
          contentPadding: EdgeInsets.zero,
          dense: true,
          title: const Text(
            'Permitir acesso interno pelo IP público (Hairpin NAT)',
          ),
          subtitle: Text(
            widget.capabilities.supportsNatReflection
                ? 'Suportado nativamente neste driver.'
                : 'Neste alvo o Hairpin NAT será emulado por regras auxiliares.',
          ),
        ),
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
              onPressed: canSave
                  ? () {
                      final ext = _extPortCtrl.text.trim();
                      final ip = _intIpCtrl.text.trim();
                      final intPort = _intPortCtrl.text.trim().isEmpty
                          ? ext
                          : _intPortCtrl.text.trim();
                      Navigator.of(context).pop(
                        FirewallNatRule(
                          id: _newRuleId('nat-pf'),
                          name: _nameCtrl.text.trim().isEmpty
                              ? 'Port Forward :$ext → $ip:$intPort'
                              : _nameCtrl.text.trim(),
                          kind: 'port_forward',
                          srcZone: 'wan',
                          destZone: resolvedDestZone,
                          proto: _proto,
                          externalPort: ext,
                          internalIp: ip,
                          internalPort: intPort,
                          reflection: _reflection,
                        ),
                      );
                    }
                  : null,
              icon: const Icon(Icons.alt_route, size: 18),
              label: const Text('Adicionar Port Forward'),
            ),
          ],
        ),
      ],
    );
  }
}

/// Assistente 4 (Modo Básico): Modelos Prontos (6 presets revisáveis).
Future<FirewallPreset?> showFirewallPresetsSheet({
  required BuildContext context,
  required List<FirewallPreset> presets,
  required FirewallDriverKind driverKind,
}) {
  return showAdaptiveFormSheet<FirewallPreset>(
    context: context,
    title: 'Modelos prontos (Presets)',
    subtitle:
        'Adiciona regras recomendadas ao rascunho para você revisar antes de aplicar.',
    maxWidth: 640,
    builder: (sheetCtx) => Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        for (final preset in presets) ...<Widget>[
          ChoiceCard(
            title: preset.title,
            subtitle: preset.description,
            icon: Icons.auto_fix_high_outlined,
            badge: preset.recommendedFor.contains(driverKind.id)
                ? 'Recomendado'
                : null,
            badgeTone: SemanticTone.success,
            onTap: () => Navigator.of(sheetCtx).pop(preset),
          ),
          const SizedBox(height: 8),
        ],
      ],
    ),
  );
}
