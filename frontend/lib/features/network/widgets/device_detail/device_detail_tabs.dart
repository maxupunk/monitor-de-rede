import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/diagnostics_dialogs.dart';
import 'package:netmonitor_app/features/network/widgets/device_detail/ignored_interfaces.dart';
import 'package:netmonitor_app/features/network/widgets/interface_link_state.dart';
import 'package:netmonitor_app/features/network/widgets/wifi_qr_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Pontos de uma métrica no tempo: a distância no eixo x é a real, e uma
/// parada na coleta aparece como espaço, não como amostras coladas.
List<MetricSeriesPoint> _metricPoints(
  List<DeviceMetricModel> metrics,
  Set<String> names, {
  int? interfaceId,
}) => <MetricSeriesPoint>[
  for (final m in metrics)
    if (names.contains(m.metricName) &&
        (interfaceId == null || m.interfaceId == interfaceId))
      if (parseDateOrNull(m.createdAt) case final at?)
        MetricSeriesPoint(
          x: at.millisecondsSinceEpoch.toDouble(),
          y: m.metricValue,
        ),
];

String Function(double) _timeAxis(List<List<MetricSeriesPoint>> series) {
  final xs = series.expand((s) => s).map((p) => p.x);
  final span = xs.isEmpty ? 0 : (xs.reduce(math.max) - xs.reduce(math.min));
  return (x) => formatAxisTime(
    DateTime.fromMillisecondsSinceEpoch(x.toInt()),
    span.toInt(),
  );
}

class DeviceOverviewTab extends ConsumerWidget {
  const DeviceOverviewTab({super.key, required this.detail});

  final DeviceDetailState detail;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final d = detail.device!;
    final cpuPoints = _metricPoints(detail.metrics, const <String>{
      'cpu_usage',
      'cpuUsagePercent',
    });
    final memPoints = _metricPoints(detail.metrics, const <String>{
      'memory_usage',
      'memoryUsagePercent',
    });
    final network = d.networkId == null
        ? null
        : ref
              .watch(networksProvider)
              .items
              .where((n) => n.id == d.networkId)
              .firstOrNull;

    final vendorModel = <String>[
      if (d.vendor != null) d.vendor!,
      if (d.model != null) d.model!,
    ].join(' · ');

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        ResponsiveGrid(
          xs: 1,
          sm: 1,
          md: 2,
          lg: 2,
          xl: 2,
          children: <Widget>[
            SectionCard(
              title: 'Identidade e Rede',
              icon: Icons.info_outline,
              child: Column(
                children: <Widget>[
                  KeyValueRow(label: 'Tipo', value: deviceTypeLabel(d.type)),
                  KeyValueRow(
                    label: 'Endereço IP',
                    value: d.ipAddress ?? '—',
                    monospace: true,
                    copyable: d.hasIp,
                  ),
                  KeyValueRow(
                    label: 'Endereço MAC',
                    value: d.macAddress ?? '—',
                    monospace: true,
                    copyable: d.macAddress != null,
                  ),
                  KeyValueRow(
                    label: 'Fabricante / Modelo',
                    value: vendorModel.trim().isEmpty ? '—' : vendorModel,
                  ),
                  KeyValueRow(
                    label: 'Sistema Operacional',
                    value:
                        d.effectiveOperatingSystem ??
                        d.operatingSystem ??
                        'Automático',
                  ),
                  KeyValueRow(label: 'Site', value: d.site?.name ?? '—'),
                  KeyValueRow(
                    label: 'Rede IP',
                    value: network != null
                        ? '${network.name} (${network.cidr})'
                        : (d.network?.name ?? '—'),
                  ),
                  KeyValueRow(
                    label: 'Pai na hierarquia',
                    value: d.parent?.name ?? 'Raiz',
                  ),
                  KeyValueRow(
                    label: 'Última atividade',
                    value: formatRelativeTime(d.lastSeenAt),
                  ),
                ],
              ),
            ),
            SectionCard(
              title: 'Disponibilidade (24h)',
              subtitle: 'Resumo dos monitores associados',
              icon: Icons.monitor_heart_outlined,
              iconTone: SemanticTone.success,
              child: detail.monitors.isEmpty
                  ? EmptyStateView(
                      title:
                          detail.failedSections.contains(
                            DeviceDetailSection.monitors,
                          )
                          ? 'Monitores não carregados'
                          : 'Nenhum monitor cadastrado',
                      icon: Icons.monitor_heart_outlined,
                    )
                  : Column(
                      children: detail.monitors
                          .map((m) {
                            final uptime = detail.uptimeByMonitor[m.id];
                            return ListTile(
                              dense: true,
                              contentPadding: EdgeInsets.zero,
                              leading: StatusIndicator.fromStatus(
                                m.status,
                                compact: true,
                              ),
                              title: Text(
                                m.name,
                                style: const TextStyle(
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                              subtitle: Text(switch (uptime) {
                                null => 'Latência atual',
                                _ when uptime.totalChecks == 0 =>
                                  'Sem verificações nas últimas 24 h',
                                _ =>
                                  'Disponível ${formatPercent(uptime.uptimePercentage)} do tempo · ${countNoun(uptime.totalChecks, 'verificação', 'verificações')}',
                              }),
                              trailing: Text(
                                formatLatency(m.latencyMs, fallback: '—'),
                                style: const TextStyle(
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                            );
                          })
                          .toList(growable: false),
                    ),
            ),
          ],
        ),
        if (cpuPoints.isNotEmpty || memPoints.isNotEmpty) ...<Widget>[
          const SizedBox(height: 12),
          SectionCard(
            title: 'Telemetria SNMP (CPU e Memória)',
            subtitle: 'Atualizada ao vivo pelo barramento SSE',
            icon: Icons.show_chart,
            child: MetricLineChart(
              height: 210,
              minY: 0,
              maxY: 100,
              yFormatter: (v) => formatPercent(v, digits: 0),
              xFormatter: _timeAxis(<List<MetricSeriesPoint>>[
                cpuPoints,
                memPoints,
              ]),
              series: <MetricLineSeries>[
                MetricLineSeries(
                  name: 'CPU %',
                  points: cpuPoints,
                  tone: SemanticTone.primary,
                ),
                MetricLineSeries(
                  name: 'Memória %',
                  points: memPoints,
                  tone: SemanticTone.info,
                ),
              ],
            ),
          ),
        ],
      ],
    );
  }
}

class DeviceInterfacesTab extends ConsumerWidget {
  const DeviceInterfacesTab({
    super.key,
    required this.device,
    required this.detail,
    required this.canWrite,
  });

  final DeviceModel device;
  final DeviceDetailState detail;
  final bool canWrite;

  void _openTrafficChart(BuildContext context, DeviceInterfaceModel iface) {
    showAdaptiveFormSheet<void>(
      context: context,
      title: 'Tráfego · ${iface.displayName}',
      subtitle: 'RX/TX ao vivo (${formatLinkSpeed(iface.speed)})',
      maxWidth: 640,
      builder: (_) => Consumer(
        builder: (context, ref, _) {
          final metrics = ref.watch(
            deviceDetailProvider.select(
              (s) => s.device?.id == device.id
                  ? s.metrics
                  : const <DeviceMetricModel>[],
            ),
          );
          final rx = _metricPoints(metrics, const <String>{
            'inBps',
            'interface_in_bps',
          }, interfaceId: iface.id);
          final tx = _metricPoints(metrics, const <String>{
            'outBps',
            'interface_out_bps',
          }, interfaceId: iface.id);
          return MetricLineChart(
            height: 240,
            yFormatter: (v) => formatBps(v),
            xFormatter: _timeAxis(<List<MetricSeriesPoint>>[rx, tx]),
            emptyText: iface.isMonitored
                ? 'Aguardando a primeira leitura de tráfego.'
                : 'Ligue o monitoramento desta interface para ver o tráfego.',
            series: <MetricLineSeries>[
              MetricLineSeries(
                name: 'Entrada (RX)',
                points: rx,
                tone: SemanticTone.success,
              ),
              MetricLineSeries(
                name: 'Saída (TX)',
                points: tx,
                tone: SemanticTone.info,
              ),
            ],
          );
        },
      ),
    );
  }

  Future<void> _setMonitoring(
    BuildContext context,
    WidgetRef ref,
    DeviceInterfaceModel iface,
    bool enabled,
  ) async {
    final ok = await ref
        .read(deviceDetailProvider.notifier)
        .setInterfaceMonitoring(device.id, iface.id, enabled);
    if (ok || !context.mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          'Não foi possível alterar o monitoramento de ${iface.displayName}. '
          '${ref.read(deviceDetailProvider).error ?? ''}',
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (detail.interfaces.isEmpty) {
      final failed = detail.failedSections.contains(
        DeviceDetailSection.interfaces,
      );
      return SectionCard(
        title: 'Interfaces SNMP',
        icon: Icons.settings_ethernet,
        child: EmptyStateView(
          title: failed
              ? 'Interfaces não carregadas'
              : 'Nenhuma interface descoberta',
          description: failed
              ? 'Use "Tentar novamente" no aviso acima.'
              : device.snmpEnabled
              ? 'Execute "Escanear SNMP" para descobrir e monitorar portas.'
              : 'Ative o SNMP no cadastro deste equipamento para descobrir as portas.',
          icon: Icons.settings_ethernet,
          action: canWrite && device.snmpEnabled
              ? FilledButton.icon(
                  onPressed: () => showSnmpScanDialog(
                    context,
                    deviceId: device.id,
                    deviceName: device.name,
                  ),
                  icon: const Icon(Icons.manage_search),
                  label: const Text('Escanear SNMP'),
                )
              : null,
        ),
      );
    }

    return SectionCard(
      title: 'Interfaces de Rede (${detail.interfaces.length})',
      subtitle: 'Tráfego ao vivo via SSE (interface:traffic)',
      icon: Icons.settings_ethernet,
      child: Column(
        children: <Widget>[
          IgnoredInterfacesNotice(
            deviceId: device.id,
            interfaces: detail.interfaces,
            canWrite: canWrite,
            busy: detail.updatingInterfaceId != null,
          ),
          ...detail.interfaces.map((iface) {
            final busy = detail.updatingInterfaceId == iface.id;
            return Column(
              children: <Widget>[
                ListTile(
                  contentPadding: EdgeInsets.zero,
                  leading: InterfaceLinkIndicator(state: iface.linkState),
                  title: Text(
                    iface.displayName,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontWeight: FontWeight.w700),
                  ),
                  subtitle: Text(
                    [
                      formatLinkSpeed(iface.speed),
                      if (iface.inBps != null) 'RX ${formatBps(iface.inBps)}',
                      if (iface.outBps != null) 'TX ${formatBps(iface.outBps)}',
                      if (iface.alias != null && iface.alias!.isNotEmpty)
                        iface.alias!,
                    ].join(' · '),
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                  trailing: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      IconButton(
                        tooltip: 'Gráfico de tráfego',
                        icon: const Icon(Icons.show_chart),
                        onPressed: () => _openTrafficChart(context, iface),
                      ),
                      if (canWrite)
                        busy
                            ? const SizedBox(
                                width: 24,
                                height: 24,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : Switch(
                                value: iface.isMonitored,
                                onChanged: detail.updatingInterfaceId != null
                                    ? null
                                    : (v) => _setMonitoring(
                                        context,
                                        ref,
                                        iface,
                                        v,
                                      ),
                              ),
                    ],
                  ),
                ),
                if (iface.isIgnoredHere)
                  IgnoredInterfaceHint(
                    onMonitor: canWrite && detail.updatingInterfaceId == null
                        ? () => _setMonitoring(context, ref, iface, true)
                        : null,
                  ),
                const Divider(height: 1),
              ],
            );
          }),
        ],
      ),
    );
  }
}

class DeviceEventsTab extends StatelessWidget {
  const DeviceEventsTab({super.key, required this.events, this.failed = false});

  final List<DeviceEventModel> events;

  /// A lista não veio do servidor: vazio aqui não quer dizer "sem eventos".
  final bool failed;

  @override
  Widget build(BuildContext context) {
    if (events.isEmpty) {
      return SectionCard(
        title: 'Eventos do Equipamento',
        icon: Icons.event_note_outlined,
        child: EmptyStateView(
          title: failed ? 'Eventos não carregados' : 'Nenhum evento recente',
          icon: Icons.event_available_outlined,
        ),
      );
    }

    return SectionCard(
      title: 'Linha do Tempo de Eventos',
      icon: Icons.event_note_outlined,
      child: Column(
        children: events
            .map((evt) {
              final tone = switch (evt.severity) {
                'critical' || 'error' => SemanticTone.error,
                'warning' => SemanticTone.warning,
                _ => SemanticTone.info,
              };
              return ListTile(
                dense: true,
                contentPadding: EdgeInsets.zero,
                leading: SemanticChip(
                  label: switch (evt.severity) {
                    'critical' => 'Crítico',
                    'error' => 'Erro',
                    'warning' => 'Atenção',
                    'info' => 'Informação',
                    _ => evt.severity,
                  },
                  tone: tone,
                  compact: true,
                ),
                title: Text(evt.message),
                subtitle: Text(
                  '${evt.eventType} · ${formatShortDateTime(evt.createdAt)}',
                ),
              );
            })
            .toList(growable: false),
      ),
    );
  }
}

class DeviceWifiTab extends ConsumerWidget {
  const DeviceWifiTab({super.key, required this.device});

  final DeviceModel device;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final wifi = ref.watch(wifiClientsProvider);
    final snapshot = wifi.snapshotFor(device.id);
    final canWrite = ref.watch(authProvider).canWriteIn(ProductArea.network);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 540;
        final actions = Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            OutlinedButton.icon(
              onPressed: () => showWifiQrSheet(
                context,
                initialSsid: snapshot?.stations.firstOrNull?.ssid ?? '',
                deviceId: device.id,
              ),
              icon: const Icon(Icons.qr_code_2, size: 18),
              label: const Text('QR Wi-Fi'),
            ),
            if (canWrite)
              FilledButton.tonalIcon(
                onPressed: wifi.requesting
                    ? null
                    : () => ref
                          .read(wifiClientsProvider.notifier)
                          .refresh(deviceId: device.id),
                icon: const Icon(Icons.refresh, size: 18),
                label: Text(
                  wifi.requesting || snapshot?.status == 'reading'
                      ? 'Lendo...'
                      : 'Atualizar AP',
                ),
              ),
          ],
        );
        final failed = snapshot?.status == 'failed';
        final stations = snapshot?.stations ?? const <WifiStationModel>[];
        final problem = wifi.error ?? (failed ? snapshot!.error : null);
        return SectionCard(
          title: 'Clientes Wi-Fi · ${device.name}',
          subtitle: snapshot?.readAt != null
              ? 'Última leitura ${formatRelativeTime(snapshot!.readAt)}'
              : 'Dados em tempo real via plugin Wi-Fi',
          icon: Icons.wifi,
          iconTone: SemanticTone.plugin,
          trailing: isCompact ? null : actions,
          footer: isCompact ? actions : null,
          child: (failed || problem != null) && stations.isEmpty
              ? NestedPanel(
                  tone: SemanticTone.error,
                  child: Text(
                    'Não foi possível ler os clientes deste AP: '
                    '${problem ?? 'sem detalhe.'}',
                  ),
                )
              : snapshot == null
              ? const EmptyStateView(
                  title: 'Ainda sem leitura deste AP',
                  description:
                      'Os clientes aparecem aqui assim que o AP for lido.',
                  icon: Icons.wifi_find,
                  tone: SemanticTone.plugin,
                )
              : stations.isEmpty
              ? const EmptyStateView(
                  title: 'Nenhum cliente Wi-Fi conectado neste AP',
                  icon: Icons.wifi_off,
                  tone: SemanticTone.plugin,
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    if (problem != null)
                      NestedPanel(
                        tone: SemanticTone.warning,
                        child: Text(
                          'O último pedido de leitura falhou: $problem '
                          'A lista é da leitura anterior.',
                        ),
                      ),
                    ...stations.map((st) {
                      return ListTile(
                        dense: true,
                        contentPadding: EdgeInsets.zero,
                        leading: SemanticChip(
                          label: formatSignalDbm(st.signalDbm),
                          tone: wifiSignalTone(st.signalDbm),
                          compact: true,
                        ),
                        title: Text(
                          st.hostname ?? st.vendor ?? st.mac,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(fontWeight: FontWeight.w700),
                        ),
                        subtitle: Text(
                          '${st.mac}${st.ip != null ? ' · ${st.ip}' : ''}'
                          '${st.ssid != null ? ' · ${st.ssid}' : ''}'
                          '${st.band != null ? ' (${wifiBandLabel(st.band)})' : ''}',
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                        ),
                        trailing: st.distance != null
                            ? Text(
                                formatDistanceRange(
                                  st.distance!.minM,
                                  st.distance!.maxM,
                                ),
                              )
                            : null,
                      );
                    }),
                  ],
                ),
        );
      },
    );
  }
}
