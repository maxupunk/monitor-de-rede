import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/network_address_utils.dart';
import 'package:netmonitor_app/features/network/models/diagnostics_models.dart';
import 'package:netmonitor_app/features/network/providers/diagnostics_provider.dart';
import 'package:netmonitor_app/features/network/widgets/diagnostics/diagnostic_run.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

// ── Traceroute ICMP Dialog (NDJSON) ──────────────────────────────────────────

Future<void> showTracerouteDialog(BuildContext context, {String? initialHost}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Traceroute ICMP',
    subtitle: 'Cada equipamento no caminho até o destino, em tempo real',
    maxWidth: 680,
    builder: (_) => _TracerouteBody(initialHost: initialHost),
  );
}

class _TracerouteBody extends ConsumerStatefulWidget {
  const _TracerouteBody({this.initialHost});

  final String? initialHost;

  @override
  ConsumerState<_TracerouteBody> createState() => _TracerouteBodyState();
}

class _TracerouteBodyState extends ConsumerState<_TracerouteBody>
    with DiagnosticRun {
  late final TextEditingController _hostCtrl;
  int _maxHops = 30;
  String _tracedHost = '';
  final List<TracerouteHop> _hops = <TracerouteHop>[];

  @override
  void initState() {
    super.initState();
    _hostCtrl = TextEditingController(text: widget.initialHost ?? '1.1.1.1');
  }

  @override
  void dispose() {
    _hostCtrl.dispose();
    super.dispose();
  }

  Future<void> _start() async {
    final host = _hostCtrl.text.trim();
    if (host.isEmpty) {
      setState(() => runError = 'Informe o endereço IP ou o nome do destino.');
      return;
    }
    _hops.clear();
    _tracedHost = host;
    await guardRun(
      () => readEvents(
        ref
            .read(diagnosticsServiceProvider)
            .streamTraceroute(
              host: host,
              maxHops: _maxHops,
              onCancelAvailable: onCancelAvailable,
            ),
        finalType: 'done',
        onEvent: (type, event) {
          if (type == 'hop') _hops.add(TracerouteHop.fromJson(event));
        },
      ),
    );
  }

  String _asText() => <String>[
    'Rota até $_tracedHost',
    for (final hop in _hops)
      '${hop.hop}. ${hop.ip ?? 'sem resposta'}'
          '${hop.hostname != null && hop.hostname != hop.ip ? ' (${hop.hostname})' : ''}'
          ' - ${_hopLabel(hop)}',
  ].join('\n');

  static String _hopLabel(TracerouteHop hop) => hop.status == 'unreachable'
      ? 'Inalcançável'
      : formatLatency(hop.avgRttMs, fallback: 'Sem resposta');

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        ResponsiveFieldRow(
          breakpoint: 480,
          children: <Widget>[
            TextField(
              controller: _hostCtrl,
              enabled: !running,
              decoration: const InputDecoration(
                labelText: 'Host ou IP destino',
                hintText: 'Ex.: 8.8.8.8 ou cloudflare.com',
              ),
            ),
            AppDropdownFormField<int>(
              initialValue: _maxHops,
              decoration: const InputDecoration(labelText: 'Máx. saltos'),
              items: const <DropdownMenuItem<int>>[
                DropdownMenuItem(
                  value: 15,
                  child: Text('15', overflow: TextOverflow.ellipsis),
                ),
                DropdownMenuItem(
                  value: 30,
                  child: Text('30', overflow: TextOverflow.ellipsis),
                ),
                DropdownMenuItem(
                  value: 45,
                  child: Text('45', overflow: TextOverflow.ellipsis),
                ),
              ],
              onChanged: running
                  ? null
                  : (v) => setState(() => _maxHops = v ?? 30),
            ),
          ],
        ),
        const SizedBox(height: 12),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            FilledButton.icon(
              onPressed: running ? null : _start,
              icon: running
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.alt_route),
              label: Text(running ? 'Traçando...' : 'Iniciar Traceroute'),
            ),
            if (running)
              OutlinedButton.icon(
                onPressed: stopRun,
                icon: const Icon(Icons.stop),
                label: const Text('Parar'),
              ),
          ],
        ),
        ...runNotices(),
        if (_hops.isNotEmpty) ...<Widget>[
          const SizedBox(height: 14),
          Text(
            'Rota até $_tracedHost',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 8),
          for (final hop in _hops) ...<Widget>[
            NestedPanel(
              tone: hop.status == 'reached'
                  ? SemanticTone.success
                  : hop.status == 'unreachable'
                  ? SemanticTone.error
                  : hop.status == 'timeout'
                  ? SemanticTone.warning
                  : null,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Row(
                children: <Widget>[
                  SizedBox(
                    width: 34,
                    child: Text(
                      '#${hop.hop}',
                      style: context.textTheme.labelLarge?.copyWith(
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          hop.ip ?? 'Não respondeu',
                          style: context.textTheme.bodyMedium?.copyWith(
                            fontFamily: 'monospace',
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        if (hop.hostname != null && hop.hostname != hop.ip)
                          Text(
                            hop.hostname!,
                            style: context.textTheme.bodySmall,
                          ),
                      ],
                    ),
                  ),
                  SemanticChip(
                    label: _hopLabel(hop),
                    tone: hop.status == 'unreachable'
                        ? SemanticTone.error
                        : hop.avgRttMs == null
                        ? SemanticTone.warning
                        : hop.avgRttMs! < 30
                        ? SemanticTone.success
                        : SemanticTone.info,
                    compact: true,
                  ),
                ],
              ),
            ),
            const SizedBox(height: 6),
          ],
          if (!running) CopyResultButton(text: _asText),
        ],
      ],
    );
  }
}

// ── Port Scan Dialog (NDJSON) ────────────────────────────────────────────────

Future<void> showPortScanDialog(BuildContext context, {String? initialHost}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Varredura de Portas',
    subtitle: 'Quais portas TCP ou UDP respondem em um endereço IP',
    maxWidth: 680,
    builder: (_) => _PortScanBody(initialHost: initialHost),
  );
}

class _PortScanBody extends ConsumerStatefulWidget {
  const _PortScanBody({this.initialHost});

  final String? initialHost;

  @override
  ConsumerState<_PortScanBody> createState() => _PortScanBodyState();
}

class _PortScanBodyState extends ConsumerState<_PortScanBody>
    with DiagnosticRun {
  static const Map<String, List<int>> _presets = <String, List<int>>{
    'Comuns': <int>[
      21,
      22,
      23,
      25,
      53,
      80,
      110,
      123,
      143,
      161,
      443,
      445,
      3389,
      8080,
      8291,
    ],
    'Web': <int>[80, 443, 8000, 8080, 8443, 3000, 5000],
    'Bancos': <int>[1433, 3306, 5432, 6379, 27017],
    'Infra / Rede': <int>[
      22,
      23,
      53,
      67,
      68,
      123,
      161,
      162,
      179,
      514,
      1723,
      8291,
      8728,
      8729,
    ],
  };

  late final TextEditingController _hostCtrl;
  final TextEditingController _portsCtrl = TextEditingController(
    text: '22, 23, 53, 80, 161, 443, 3389, 8080, 8291',
  );
  String _protocol = 'tcp';
  String _profile = 'fast';
  bool _onlyOpen = false;
  String _scannedTarget = '';
  final List<PortScanItem> _items = <PortScanItem>[];

  @override
  void initState() {
    super.initState();
    _hostCtrl = TextEditingController(text: widget.initialHost ?? '');
  }

  @override
  void dispose() {
    _hostCtrl.dispose();
    _portsCtrl.dispose();
    super.dispose();
  }

  /// Portas da lista (`22, 80, 8000-8010`) e o que não deu para entender.
  static ({List<int> ports, List<String> invalid}) _parsePorts(String text) {
    final ports = <int>{};
    final invalid = <String>[];
    bool valid(int? port) => port != null && port >= 1 && port <= 65535;
    for (final token in text.split(RegExp(r'[\s,;]+'))) {
      if (token.isEmpty) continue;
      final parts = token.split('-');
      final start = int.tryParse(parts.first);
      final end = int.tryParse(parts.last);
      if (parts.length > 2 || !valid(start) || !valid(end) || start! > end!) {
        invalid.add(token);
        continue;
      }
      for (var port = start; port <= end; port++) {
        ports.add(port);
      }
    }
    return (ports: ports.toList()..sort(), invalid: invalid);
  }

  Future<void> _start() async {
    final host = _hostCtrl.text.trim();
    final (:ports, :invalid) = _parsePorts(_portsCtrl.text);
    final problem = !isIpLiteral(host)
        ? 'Informe um endereço IP válido (ex.: 192.168.0.10).'
        : invalid.isNotEmpty
        ? 'Não entendi: ${invalid.join(', ')}. Use portas de 1 a 65535 ou faixas como 8000-8010.'
        : ports.isEmpty
        ? 'Informe ao menos uma porta.'
        : null;
    if (problem != null) {
      setState(() {
        clearRun();
        runError = problem;
      });
      return;
    }
    _items.clear();
    _scannedTarget = '$host (${_protocol.toUpperCase()})';
    await guardRun(
      () => readEvents(
        ref
            .read(diagnosticsServiceProvider)
            .streamPortScan(
              host: host,
              protocol: _protocol,
              ports: ports,
              profile: _profile,
              onCancelAvailable: onCancelAvailable,
            ),
        finalType: 'done',
        onEvent: (type, event) {
          if (type == 'result') _items.add(PortScanItem.fromJson(event));
        },
      ),
    );
  }

  static String _statusLabel(String status) => switch (status) {
    'open' => 'Aberta',
    'closed' => 'Fechada',
    'filtered' => 'Sem resposta (filtrada)',
    'open|filtered' => 'Aberta ou filtrada',
    'error' => 'Erro',
    _ => status,
  };

  String _asText() => <String>[
    'Portas de $_scannedTarget',
    for (final item in _items)
      '${item.port}/${item.protocol} ${_statusLabel(item.status)}'
          '${item.service != null ? ' (${item.service})' : ''}',
  ].join('\n');

  @override
  Widget build(BuildContext context) {
    final visible = _onlyOpen
        ? _items
              .where((i) => i.status == 'open' || i.status == 'open|filtered')
              .toList()
        : _items;
    final openCount = _items.where((i) => i.status == 'open').length;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        ResponsiveFieldRow(
          breakpoint: 640,
          children: <Widget>[
            TextField(
              controller: _hostCtrl,
              enabled: !running,
              decoration: const InputDecoration(
                labelText: 'Endereço IP',
                hintText: 'Ex.: 192.168.0.10',
              ),
            ),
            AppDropdownFormField<String>(
              initialValue: _protocol,
              decoration: const InputDecoration(labelText: 'Protocolo'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(
                  value: 'tcp',
                  child: Text('TCP', overflow: TextOverflow.ellipsis),
                ),
                DropdownMenuItem(
                  value: 'udp',
                  child: Text('UDP', overflow: TextOverflow.ellipsis),
                ),
              ],
              onChanged: running
                  ? null
                  : (v) => setState(() => _protocol = v ?? 'tcp'),
            ),
            AppDropdownFormField<String>(
              initialValue: _profile,
              decoration: const InputDecoration(labelText: 'Perfil'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(
                  value: 'fast',
                  child: Text('Rápido', overflow: TextOverflow.ellipsis),
                ),
                DropdownMenuItem(
                  value: 'reliable',
                  child: Text('Confiável', overflow: TextOverflow.ellipsis),
                ),
                DropdownMenuItem(
                  value: 'complete',
                  child: Text('Completo', overflow: TextOverflow.ellipsis),
                ),
              ],
              onChanged: running
                  ? null
                  : (v) => setState(() => _profile = v ?? 'fast'),
            ),
          ],
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _portsCtrl,
          enabled: !running,
          decoration: const InputDecoration(
            labelText: 'Portas (lista ou faixa, ex: 22, 80, 8000-8010)',
          ),
        ),
        const SizedBox(height: 8),
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: _presets.entries
              .map((entry) {
                return ActionChip(
                  label: Text(entry.key),
                  onPressed: running
                      ? null
                      : () => setState(
                          () => _portsCtrl.text = entry.value.join(', '),
                        ),
                );
              })
              .toList(growable: false),
        ),
        const SizedBox(height: 12),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            FilledButton.icon(
              onPressed: running ? null : _start,
              icon: const Icon(Icons.radar),
              label: Text(running ? 'Escaneando...' : 'Iniciar varredura'),
            ),
            if (running)
              OutlinedButton.icon(
                onPressed: stopRun,
                icon: const Icon(Icons.stop),
                label: const Text('Cancelar'),
              ),
            FilterChip(
              label: Text('Apenas abertas ($openCount)'),
              selected: _onlyOpen,
              onSelected: (v) => setState(() => _onlyOpen = v),
            ),
          ],
        ),
        ...runNotices(),
        if (_items.isNotEmpty) ...<Widget>[
          const SizedBox(height: 12),
          Text(
            'Portas de $_scannedTarget · ${countNoun(_items.length, 'verificada', 'verificadas')}',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 8),
          if (visible.isEmpty)
            NestedPanel(
              tone: SemanticTone.info,
              child: Text(
                running
                    ? 'Nenhuma porta aberta até agora.'
                    : 'Nenhuma porta aberta entre as verificadas.',
              ),
            ),
          for (final item in visible) ...<Widget>[
            NestedPanel(
              tone: item.status == 'open' ? SemanticTone.success : null,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Row(
                children: <Widget>[
                  SizedBox(
                    width: 82,
                    child: Text(
                      '${item.port}/${item.protocol}',
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  Expanded(
                    child: Text(
                      item.service ?? 'serviço desconhecido',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  Text(
                    formatLatency(item.latencyMs),
                    style: context.textTheme.bodySmall,
                  ),
                  const SizedBox(width: 8),
                  SemanticChip(
                    label: _statusLabel(item.status),
                    tone: item.status == 'open'
                        ? SemanticTone.success
                        : item.status == 'error'
                        ? SemanticTone.error
                        : item.status.contains('filtered')
                        ? SemanticTone.warning
                        : SemanticTone.secondary,
                    compact: true,
                  ),
                ],
              ),
            ),
            const SizedBox(height: 6),
          ],
          if (!running) CopyResultButton(text: _asText),
        ],
      ],
    );
  }
}
