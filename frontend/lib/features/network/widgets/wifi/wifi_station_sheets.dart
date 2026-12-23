import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_action_sheets.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_logic.dart';
import 'package:netmonitor_app/features/network/widgets/wifi_qr_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Future<void> showWifiWatchClientSheet(
  BuildContext context, {
  required WifiStationRow row,
  WifiWatchedClientModel? existing,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: existing != null
        ? 'Renomear aparelho vigiado'
        : 'Vigiar aparelho Wi-Fi',
    subtitle: row.station.mac,
    builder: (ctx) => _WifiWatchClientFormBody(
      row: row,
      existing: existing,
      onDone: () => Navigator.of(ctx).pop(),
    ),
  );
}

class _WifiWatchClientFormBody extends ConsumerStatefulWidget {
  const _WifiWatchClientFormBody({
    required this.row,
    this.existing,
    required this.onDone,
  });

  final WifiStationRow row;
  final WifiWatchedClientModel? existing;
  final VoidCallback onDone;

  @override
  ConsumerState<_WifiWatchClientFormBody> createState() =>
      _WifiWatchClientFormBodyState();
}

class _WifiWatchClientFormBodyState
    extends ConsumerState<_WifiWatchClientFormBody> {
  late final TextEditingController _nameCtrl;
  bool _saving = false;
  String? _nameError;
  String? _error;

  @override
  void initState() {
    super.initState();
    _nameCtrl = TextEditingController(
      text: widget.existing?.name ?? widget.row.displayName,
    );
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    super.dispose();
  }

  Future<void> _unwatch() async {
    final existing = widget.existing;
    if (existing == null || _saving) return;
    await _run(
      () => ref.read(wifiClientsProvider.notifier).unwatch(existing.id),
    );
  }

  Future<void> _run(Future<WifiActionOutcome<bool>> Function() action) async {
    setState(() {
      _saving = true;
      _nameError = null;
      _error = null;
    });
    final outcome = await action();
    if (!mounted) return;
    if (outcome.value == true) {
      widget.onDone();
    } else {
      setState(() {
        _saving = false;
        _error = outcome.error;
      });
    }
  }

  Future<void> _save() async {
    if (_saving) return;
    final trimmed = _nameCtrl.text.trim();
    if (trimmed.isEmpty) {
      setState(() => _nameError = 'Informe um apelido.');
      return;
    }
    final existing = widget.existing;
    final notifier = ref.read(wifiClientsProvider.notifier);
    await _run(
      () => existing != null
          ? notifier.renameWatched(existing.id, trimmed)
          : notifier.watch(widget.row.station.mac, trimmed),
    );
  }

  @override
  Widget build(BuildContext context) {
    final existing = widget.existing;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        TextField(
          controller: _nameCtrl,
          decoration: InputDecoration(
            labelText: 'Apelido do aparelho',
            errorText: _nameError,
          ),
        ),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 14),
        SymmetricalActionBar(
          children: <Widget>[
            if (existing != null)
              OutlinedButton(
                onPressed: _saving ? null : _unwatch,
                child: const Text(
                  'Deixar de vigiar',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              )
            else
              OutlinedButton(
                onPressed: _saving ? null : widget.onDone,
                child: const Text('Cancelar'),
              ),
            FilledButton.icon(
              onPressed: _saving ? null : _save,
              icon: const Icon(Icons.star_outline),
              label: const Text('Salvar'),
            ),
          ],
        ),
      ],
    );
  }
}

void showWifiStationInspectorSheet(
  BuildContext context, {
  required WidgetRef ref,
  required WifiStationRow row,
}) {
  ref.read(wifiClientsProvider.notifier).fetchRoaming(row.station.mac);

  showAdaptiveFormSheet<void>(
    context: context,
    title: row.displayName,
    subtitle: row.station.mac,
    maxWidth: 600,
    builder: (_) => WifiStationInspector(initial: row),
  );
}

/// O painel de um aparelho. Acompanha o aparelho pelo MAC no estado ao vivo
/// (SSE): se ele trocar de AP com o painel aberto, a tela mostra onde está.
class WifiStationInspector extends ConsumerWidget {
  const WifiStationInspector({super.key, required this.initial});

  final WifiStationRow initial;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final canWrite = ref.watch(authProvider).canWrite;
    final wifi = ref.watch(wifiClientsProvider);
    final live = wifiLiveRow(wifi.rows, initial.station.mac);
    final lastAp = wifi.snapshotFor(initial.deviceId);
    final row = live ?? initial;
    final st = row.station;
    final watched = wifi.watchedByMac[st.mac.toLowerCase()];
    final pingState = wifi.pingFor(row.deviceId, st.mac);
    final roamHist = wifi.roamHistory[st.mac];
    final steerTargets = wifiSteerTargets(wifi.devices, row);
    final downlink = wifiDownlinkLabel(st);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (live == null && lastAp?.status == 'failed')
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              '${initial.deviceName} não respondeu à última leitura '
              '(${lastAp!.error ?? 'sem detalhe'}), então não dá para saber se '
              'o aparelho continua conectado. Os dados abaixo são da leitura '
              'anterior.',
            ),
          )
        else if (live == null)
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Nenhum AP enxerga este aparelho agora — ele saiu do Wi-Fi ou '
              'está trocando de AP. Os dados abaixo são da última leitura.',
            ),
          )
        else if (live.deviceId != initial.deviceId)
          NestedPanel(
            tone: SemanticTone.success,
            child: Text(
              'Trocou de AP: agora em ${live.deviceName} '
              '(antes em ${initial.deviceName}).',
            ),
          ),
        if (live == null || live.deviceId != initial.deviceId)
          const SizedBox(height: 10),
        _ConnectionHeader(row: row),
        const SizedBox(height: 12),
        KeyValueRow(
          label: 'MAC',
          value: st.mac,
          monospace: true,
          copyable: true,
        ),
        KeyValueRow(label: 'IP', value: st.ip ?? '—', monospace: true),
        KeyValueRow(
          label: 'Fabricante',
          value: st.vendor ?? (st.randomizedMac ? 'MAC privado' : '—'),
        ),
        if (st.bssid != null)
          KeyValueRow(label: 'BSSID', value: st.bssid!, monospace: true),
        if (st.channel != null)
          KeyValueRow(
            label: 'Canal',
            value:
                '${st.channel}'
                '${st.channelWidthMhz != null ? ' · ${st.channelWidthMhz} MHz' : ''}',
          ),
        KeyValueRow(
          label: 'Sinal (RSSI)',
          value:
              '${formatSignalDbm(st.signalDbm)} (${wifiGradeLabel(st.signalGrade)})',
        ),
        if (st.snrDb != null)
          KeyValueRow(label: 'SNR', value: '${st.snrDb} dB'),
        if (st.txRateBps != null || st.rxRateBps != null)
          KeyValueRow(
            label: 'Taxa PHY (AP → aparelho / volta)',
            value:
                '${formatBps(st.txRateBps)} / ${formatBps(st.rxRateBps)}'
                '${downlink != null ? ' · $downlink' : ''}',
          ),
        if (st.connectedS != null)
          KeyValueRow(
            label: 'Conectado há',
            value: formatDurationSeconds(st.connectedS),
          ),
        if (st.healthReason != null) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text(st.healthReason!),
          ),
        ],
        if (st.distance != null) ...<Widget>[
          const SizedBox(height: 12),
          WifiDistancePanel(
            distance: st.distance!,
            onCalibrate: canWrite
                ? () => showWifiCalibrateSheet(context, row: row)
                : null,
          ),
        ],
        const SizedBox(height: 12),
        if (canWrite && (row.canSteer || row.canDisconnect)) ...<Widget>[
          Text(
            'Ações no aparelho',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          SymmetricalActionBar(
            children: <Widget>[
              if (row.canSteer)
                FilledButton.tonalIcon(
                  onPressed: live == null || steerTargets.isEmpty
                      ? null
                      : () => showWifiSteerSheet(context, row: row),
                  icon: const Icon(Icons.swap_horiz, size: 18),
                  label: const Text(
                    'Trocar de AP',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              if (row.canDisconnect)
                OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(
                    foregroundColor: context.semanticColors.error,
                    side: BorderSide(color: context.semanticColors.error),
                  ),
                  onPressed: live == null
                      ? null
                      : () => showWifiDisconnectSheet(context, row: row),
                  icon: const Icon(Icons.link_off, size: 18),
                  label: const Text(
                    'Desconectar',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
            ],
          ),
          if (row.canSteer && steerTargets.isEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              'Para trocar de AP, a rede ${st.ssid ?? 'deste aparelho'} '
              'precisa estar no ar em outro AP.',
              style: context.textTheme.bodySmall,
            ),
          ],
          const SizedBox(height: 10),
        ],
        SymmetricalActionBar(
          children: <Widget>[
            if (canWrite && row.canPing && st.ip != null)
              FilledButton.tonalIcon(
                onPressed: pingState?.loading == true
                    ? null
                    : () => ref
                          .read(wifiClientsProvider.notifier)
                          .pingStation(row),
                icon: const Icon(Icons.network_ping, size: 18),
                label: Text(
                  pingState?.loading == true ? 'Medindo...' : 'Ping pelo AP',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            if (canWrite)
              OutlinedButton.icon(
                onPressed: () => showWifiWatchClientSheet(
                  context,
                  row: row,
                  existing: watched,
                ),
                icon: Icon(
                  watched != null ? Icons.star : Icons.star_border,
                  size: 18,
                ),
                label: Text(
                  watched != null
                      ? 'Vigiado (${watched.name})'
                      : 'Vigiar aparelho',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            OutlinedButton.icon(
              onPressed: () => showWifiQrSheet(
                context,
                initialSsid: st.ssid ?? '',
                deviceId: row.deviceId,
              ),
              icon: const Icon(Icons.qr_code_2, size: 18),
              label: const Text(
                'QR Wi-Fi',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
        if (pingState?.result != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(
            tone: switch (pingState!.result!) {
              WifiPingResultModel(received: 0) => SemanticTone.error,
              WifiPingResultModel(lossPct: 0) => SemanticTone.success,
              _ => SemanticTone.warning,
            },
            child: Text(
              pingState.result!.received == 0
                  ? 'Ping do AP até ${pingState.result!.target}: '
                        'nenhuma resposta (0/${pingState.result!.sent})'
                  : 'Ping do AP até ${pingState.result!.target}: '
                        '${formatLatency(pingState.result!.avgMs)} · '
                        '${pingState.result!.received}/${pingState.result!.sent} recebidos',
            ),
          ),
        ] else if (pingState?.error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(pingState!.error!)),
        ],
        const Divider(height: 24),
        Text(
          'Histórico de Roaming',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 6),
        if (roamHist?.loading == true)
          const LinearProgressIndicator()
        else if (roamHist?.error != null)
          InlineErrorPanel(
            message: roamHist!.error!,
            onRetry: () => ref
                .read(wifiClientsProvider.notifier)
                .fetchRoaming(initial.station.mac),
          )
        else if (roamHist == null || roamHist.events.isEmpty)
          Text(
            'Nenhuma troca de AP registrada.',
            style: context.textTheme.bodySmall,
          )
        else
          for (final roam in roamHist.events.take(10))
            ListTile(
              dense: true,
              contentPadding: EdgeInsets.zero,
              leading: Icon(
                roam.pingPong ? Icons.warning_amber : Icons.swap_horiz,
                color: roam.pingPong
                    ? context.semanticColors.warning
                    : context.semanticColors.plugin,
              ),
              title: Text('${roam.fromDeviceName} -> ${roam.toDeviceName}'),
              subtitle: Text(
                '${formatShortDateTime(roam.occurredAt)}'
                '${roam.signalBeforeDbm != null ? ' · ${roam.signalBeforeDbm} -> ${roam.signalAfterDbm ?? '?'} dBm' : ''}',
              ),
            ),
      ],
    );
  }
}

/// Onde o aparelho está: a rede (SSID), a banda e o AP — o que o operador
/// procura primeiro.
class _ConnectionHeader extends StatelessWidget {
  const _ConnectionHeader({required this.row});

  final WifiStationRow row;

  @override
  Widget build(BuildContext context) {
    final st = row.station;
    return Wrap(
      spacing: 8,
      runSpacing: 6,
      children: <Widget>[
        SemanticChip(
          label: st.ssid ?? 'Rede desconhecida',
          tone: SemanticTone.primary,
          icon: Icons.wifi,
          filled: true,
        ),
        if (st.band != null)
          SemanticChip(
            label: wifiBandLabel(st.band),
            tone: SemanticTone.info,
            icon: Icons.settings_input_antenna,
          ),
        SemanticChip(
          label: row.deviceName,
          tone: SemanticTone.secondary,
          icon: Icons.router_outlined,
        ),
        SemanticChip(
          label: formatSignalDbm(st.signalDbm),
          tone: wifiSignalTone(st.signalDbm),
          icon: Icons.signal_cellular_alt,
        ),
      ],
    );
  }
}

/// A distância estimada com a confiança e o porquê (as evidências que o
/// servidor juntou: sinal, taxa do AP, calibração).
class WifiDistancePanel extends StatelessWidget {
  const WifiDistancePanel({
    super.key,
    required this.distance,
    this.onCalibrate,
  });

  final WifiDistanceModel distance;

  /// `null` para quem não pode calibrar (visualizador).
  final VoidCallback? onCalibrate;

  @override
  Widget build(BuildContext context) {
    return NestedPanel(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(
                Icons.straighten,
                size: 20,
                color: context.colorScheme.primary,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  'Distância até o AP',
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              SemanticChip(
                label: wifiConfidenceLabel(distance.confidence),
                tone: wifiConfidenceTone(distance.confidence),
                compact: true,
              ),
            ],
          ),
          const SizedBox(height: 8),
          Text(
            formatDistanceRange(distance.minM, distance.maxM),
            style: context.textTheme.headlineSmall?.copyWith(
              fontWeight: FontWeight.w800,
            ),
          ),
          if (distance.operatorCalibrated)
            Text(
              'Calibrada por você para este aparelho.',
              style: context.textTheme.bodySmall?.copyWith(
                color: context.semanticColors.success,
                fontWeight: FontWeight.w600,
              ),
            ),
          if (distance.basis.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            for (final reason in distance.basis)
              Padding(
                padding: const EdgeInsets.only(bottom: 4),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    const Padding(
                      padding: EdgeInsets.only(top: 2, right: 6),
                      child: Icon(Icons.check_circle_outline, size: 14),
                    ),
                    Expanded(
                      child: Text(reason, style: context.textTheme.bodySmall),
                    ),
                  ],
                ),
              ),
          ],
          if (onCalibrate != null) ...<Widget>[
            const SizedBox(height: 6),
            Align(
              alignment: Alignment.centerLeft,
              child: TextButton.icon(
                onPressed: onCalibrate,
                icon: const Icon(Icons.tune, size: 18),
                label: Text(
                  distance.operatorCalibrated
                      ? 'Refazer ou remover calibração'
                      : 'Calibrar com a distância real',
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}
