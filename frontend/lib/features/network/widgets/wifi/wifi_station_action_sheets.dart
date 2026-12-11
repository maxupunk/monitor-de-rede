import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_logic.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Mostra o retorno de uma ação no aparelho na tela de baixo (o painel já
/// fechou).
void _announce(ScaffoldMessengerState? messenger, String message) {
  messenger
    ?..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(message)));
}

// ── Trocar de AP ─────────────────────────────────────────────────────────────

/// Escolher o AP de destino e pedir a troca (802.11v), com a opção de forçar.
Future<void> showWifiSteerSheet(
  BuildContext context, {
  required WifiStationRow row,
}) {
  final messenger = ScaffoldMessenger.maybeOf(context);
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Trocar de AP',
    subtitle: '${row.displayName} · rede ${row.station.ssid ?? '—'}',
    builder: (ctx) => _WifiSteerBody(
      row: row,
      onDone: (message) {
        Navigator.of(ctx).pop();
        _announce(messenger, message);
      },
    ),
  );
}

class _WifiSteerBody extends ConsumerStatefulWidget {
  const _WifiSteerBody({required this.row, required this.onDone});

  final WifiStationRow row;
  final ValueChanged<String> onDone;

  @override
  ConsumerState<_WifiSteerBody> createState() => _WifiSteerBodyState();
}

class _WifiSteerBodyState extends ConsumerState<_WifiSteerBody> {
  int? _targetId;
  bool _force = false;
  bool _sending = false;
  String? _error;

  Future<void> _send(WifiSteerTarget target) async {
    if (_sending) return;
    setState(() {
      _sending = true;
      _error = null;
    });
    final outcome = await ref
        .read(wifiClientsProvider.notifier)
        .steer(row: widget.row, targetDeviceId: target.deviceId, force: _force);
    if (!mounted) return;
    final result = outcome.value;
    if (result != null) {
      widget.onDone(
        '${result.message} Acompanhe no painel: a troca aparece em instantes.',
      );
    } else {
      setState(() {
        _sending = false;
        _error = outcome.error;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final wifi = ref.watch(wifiClientsProvider);
    final targets = wifiSteerTargets(wifi.devices, widget.row);
    // Sem escolha (ou escolha que sumiu), o primeiro: mesma banda e menos cheio.
    final chosen =
        targets.where((t) => t.deviceId == _targetId).firstOrNull ??
        targets.firstOrNull;
    final st = widget.row.station;

    if (targets.isEmpty) {
      return NestedPanel(
        tone: SemanticTone.warning,
        child: Text(
          'Nenhum outro AP transmite a rede ${st.ssid ?? '—'} agora. '
          'Para trocar de AP, a mesma rede precisa estar no ar em outro '
          'roteador (aba APs e Redes).',
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          'Agora em ${widget.row.deviceName} · ${formatSignalDbm(st.signalDbm)}. '
          'Para onde ele deve ir?',
          style: context.textTheme.bodyMedium,
        ),
        const SizedBox(height: 10),
        for (final target in targets) ...<Widget>[
          ChoiceCard(
            title: target.deviceName,
            subtitle:
                '${wifiBandLabel(target.network.band)} · canal '
                '${target.network.channel ?? '—'} · '
                '${countNoun(target.clientCount, 'aparelho', 'aparelhos')}',
            icon: Icons.router_outlined,
            selected: target.deviceId == chosen?.deviceId,
            badge: target.sameBand ? 'Mesma banda' : null,
            onTap: _sending
                ? null
                : () => setState(() => _targetId = target.deviceId),
          ),
          const SizedBox(height: 8),
        ],
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: _force,
          onChanged: _sending ? null : (v) => setState(() => _force = v),
          title: const Text('Forçar se ele ignorar o pedido'),
          subtitle: const Text(
            'Se o aparelho não sair em alguns segundos, ele é desconectado e '
            'não pode voltar a este AP por 20 s — o bastante para entrar em '
            'outro. A conexão cai por um instante.',
          ),
        ),
        NestedPanel(
          tone: SemanticTone.info,
          child: const Text(
            'O pedido usa o 802.11v (roaming rápido): o aparelho decide se '
            'aceita. Celulares e notebooks costumam aceitar; câmeras e '
            'tomadas inteligentes quase nunca — para eles, use "Forçar".',
          ),
        ),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 14),
        SymmetricalActionBar(
          children: <Widget>[
            OutlinedButton(
              onPressed: _sending ? null : () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton.icon(
              onPressed: _sending || chosen == null
                  ? null
                  : () => _send(chosen),
              icon: _sending
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.swap_horiz, size: 18),
              label: Text(_sending ? 'Pedindo...' : 'Pedir troca'),
            ),
          ],
        ),
      ],
    );
  }
}

// ── Desconectar ──────────────────────────────────────────────────────────────

/// Desconectar o aparelho deste AP, com bloqueio opcional da volta.
Future<void> showWifiDisconnectSheet(
  BuildContext context, {
  required WifiStationRow row,
}) {
  final messenger = ScaffoldMessenger.maybeOf(context);
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Desconectar aparelho',
    subtitle: '${row.displayName} · ${row.deviceName}',
    builder: (ctx) => _WifiDisconnectBody(
      row: row,
      onDone: (message) {
        Navigator.of(ctx).pop();
        _announce(messenger, message);
      },
    ),
  );
}

class _WifiDisconnectBody extends ConsumerStatefulWidget {
  const _WifiDisconnectBody({required this.row, required this.onDone});

  final WifiStationRow row;
  final ValueChanged<String> onDone;

  @override
  ConsumerState<_WifiDisconnectBody> createState() =>
      _WifiDisconnectBodyState();
}

class _WifiDisconnectBodyState extends ConsumerState<_WifiDisconnectBody> {
  int _banS = 0;
  bool _sending = false;
  String? _error;

  Future<void> _send() async {
    if (_sending) return;
    setState(() {
      _sending = true;
      _error = null;
    });
    final outcome = await ref
        .read(wifiClientsProvider.notifier)
        .disconnect(row: widget.row, banS: _banS);
    if (!mounted) return;
    final result = outcome.value;
    if (result != null) {
      widget.onDone(result.message);
    } else {
      setState(() {
        _sending = false;
        _error = outcome.error;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final semantics = context.semanticColors;
    final options = wifiDisconnectBanOptions.map((o) => o.$1).toList();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          'O aparelho sai do Wi-Fi de ${widget.row.deviceName}. Sem bloqueio, '
          'ele costuma voltar sozinho em segundos — útil para destravar a '
          'conexão ou fazê-lo escolher de novo o AP.',
          style: context.textTheme.bodyMedium,
        ),
        const SizedBox(height: 12),
        AppDropdownFormField<int>(
          key: ValueKey<int>(_banS),
          initialValue: options.contains(_banS) ? _banS : 0,
          decoration: const InputDecoration(labelText: 'Depois de desconectar'),
          items: <DropdownMenuItem<int>>[
            for (final (seconds, label) in wifiDisconnectBanOptions)
              DropdownMenuItem<int>(
                value: seconds,
                child: Text(label, overflow: TextOverflow.ellipsis),
              ),
          ],
          onChanged: _sending ? null : (v) => setState(() => _banS = v ?? 0),
        ),
        if (_banS > 0) ...<Widget>[
          const SizedBox(height: 10),
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Durante o bloqueio ele não entra neste AP. Se não houver outro '
              'AP com a mesma rede ao alcance, ficará sem Wi-Fi até o fim do '
              'bloqueio.',
            ),
          ),
        ],
        if (_error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 14),
        SymmetricalActionBar(
          children: <Widget>[
            OutlinedButton(
              onPressed: _sending ? null : () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton.icon(
              style: FilledButton.styleFrom(
                backgroundColor: semantics.error,
                foregroundColor: semantics.onError,
              ),
              onPressed: _sending ? null : _send,
              icon: _sending
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.link_off, size: 18),
              label: Text(_sending ? 'Desconectando...' : 'Desconectar'),
            ),
          ],
        ),
      ],
    );
  }
}

// ── Calibrar a distância ─────────────────────────────────────────────────────

/// Os limites que o servidor aceita (`calibration::METERS`).
const double _minCalibrationMeters = 0.5;
const double _maxCalibrationMeters = 100;

/// Validação do campo de distância (puro, testável).
String? validateCalibrationMeters(String? text) {
  final meters = parseUserDecimal(text);
  if (meters == null) return 'Informe a distância em metros.';
  if (meters < _minCalibrationMeters || meters > _maxCalibrationMeters) {
    return 'Use um valor entre 0,5 e 100 metros.';
  }
  return null;
}

/// "Este aparelho está a X m deste AP": ensina o desvio dele ao modelo.
Future<void> showWifiCalibrateSheet(
  BuildContext context, {
  required WifiStationRow row,
}) {
  final messenger = ScaffoldMessenger.maybeOf(context);
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Calibrar distância',
    subtitle: '${row.displayName} · ${row.deviceName}',
    builder: (ctx) => _WifiCalibrateBody(
      row: row,
      onDone: (message) {
        Navigator.of(ctx).pop();
        _announce(messenger, message);
      },
    ),
  );
}

class _WifiCalibrateBody extends ConsumerStatefulWidget {
  const _WifiCalibrateBody({required this.row, required this.onDone});

  final WifiStationRow row;
  final ValueChanged<String> onDone;

  @override
  ConsumerState<_WifiCalibrateBody> createState() => _WifiCalibrateBodyState();
}

class _WifiCalibrateBodyState extends ConsumerState<_WifiCalibrateBody> {
  final _formKey = GlobalKey<FormState>();
  final _metersCtrl = TextEditingController();
  bool _sending = false;
  String? _error;

  @override
  void dispose() {
    _metersCtrl.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    if (_sending || !(_formKey.currentState?.validate() ?? false)) return;
    final meters = parseUserDecimal(_metersCtrl.text);
    if (meters == null) return;
    setState(() {
      _sending = true;
      _error = null;
    });
    final outcome = await ref
        .read(wifiClientsProvider.notifier)
        .calibrate(row: widget.row, meters: meters);
    if (!mounted) return;
    if (outcome.value != null) {
      widget.onDone(
        'Distância calibrada. As próximas leituras de ${widget.row.displayName} '
        'já usam a correção.',
      );
    } else {
      setState(() {
        _sending = false;
        _error = outcome.error;
      });
    }
  }

  Future<void> _remove() async {
    if (_sending) return;
    setState(() {
      _sending = true;
      _error = null;
    });
    final outcome = await ref
        .read(wifiClientsProvider.notifier)
        .removeCalibration(widget.row.station.mac);
    if (!mounted) return;
    if (outcome.value == true) {
      widget.onDone('Calibração removida: a distância volta a ser estimada.');
    } else {
      setState(() {
        _sending = false;
        _error = outcome.error;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final st = widget.row.station;
    final calibrated = st.distance?.operatorCalibrated == true;
    return Form(
      key: _formKey,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            'Cada aparelho tem antena e potência diferentes: um pode estar '
            'perto com sinal fraco, outro longe com sinal bom. Coloque o '
            'aparelho a uma distância conhecida de ${widget.row.deviceName} '
            '(medida com trena ou passos) e informe abaixo. O NetMonitor '
            'aprende o quanto ele foge do esperado e corrige as próximas '
            'estimativas — nesta banda (${wifiBandLabel(st.band)}).',
            style: context.textTheme.bodyMedium,
          ),
          const SizedBox(height: 12),
          TextFormField(
            controller: _metersCtrl,
            enabled: !_sending,
            autofocus: true,
            keyboardType: const TextInputType.numberWithOptions(decimal: true),
            decoration: InputDecoration(
              labelText: 'Distância real até o AP',
              suffixText: 'm',
              helperText:
                  'Sinal agora: ${formatSignalDbm(st.signalDbm)}. Faça com o '
                  'aparelho parado.',
            ),
            validator: validateCalibrationMeters,
            onFieldSubmitted: (_) => _save(),
          ),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          const SizedBox(height: 14),
          SymmetricalActionBar(
            children: <Widget>[
              if (calibrated)
                OutlinedButton(
                  onPressed: _sending ? null : _remove,
                  child: const Text(
                    'Remover calibração',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                )
              else
                OutlinedButton(
                  onPressed: _sending
                      ? null
                      : () => Navigator.of(context).pop(),
                  child: const Text('Cancelar'),
                ),
              FilledButton.icon(
                onPressed: _sending ? null : _save,
                icon: const Icon(Icons.straighten, size: 18),
                label: Text(_sending ? 'Calibrando...' : 'Calibrar'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}
