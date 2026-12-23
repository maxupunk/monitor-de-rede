import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';

/// Um AP para onde o aparelho pode ir: transmite a mesma rede (SSID).
@immutable
class WifiSteerTarget {
  const WifiSteerTarget({
    required this.snapshot,
    required this.network,
    required this.sameBand,
  });

  final WifiDeviceSnapshotModel snapshot;
  final WifiNetworkModel network;

  /// A rede no destino está na mesma banda em que o aparelho está agora.
  final bool sameBand;

  int get deviceId => snapshot.deviceId;
  String get deviceName => snapshot.deviceName;

  /// Quantos aparelhos já estão no AP (ajuda a não lotar um AP só).
  int get clientCount => snapshot.stations.length;
}

/// Os APs para onde [row] pode ser levado: os outros APs que transmitem o
/// mesmo SSID, com BSSID e canal (o relatório 802.11v precisa deles). A mesma
/// banda primeiro, depois o AP com menos aparelhos.
List<WifiSteerTarget> wifiSteerTargets(
  Iterable<WifiDeviceSnapshotModel> snapshots,
  WifiStationRow row,
) {
  final ssid = row.station.ssid;
  if (ssid == null || ssid.isEmpty) return const <WifiSteerTarget>[];
  final targets = <WifiSteerTarget>[];
  for (final snapshot in snapshots) {
    if (snapshot.deviceId == row.deviceId) continue;
    final candidates = snapshot.networks
        .where((n) => n.ssid == ssid && n.bssid != null && n.channel != null)
        .toList(growable: false);
    if (candidates.isEmpty) continue;
    final sameBand = candidates
        .where((n) => n.band != null && n.band == row.station.band)
        .firstOrNull;
    targets.add(
      WifiSteerTarget(
        snapshot: snapshot,
        network: sameBand ?? candidates.first,
        sameBand: sameBand != null,
      ),
    );
  }
  targets.sort((a, b) {
    if (a.sameBand != b.sameBand) return a.sameBand ? -1 : 1;
    final byLoad = a.clientCount.compareTo(b.clientCount);
    return byLoad != 0 ? byLoad : a.deviceName.compareTo(b.deviceName);
  });
  return targets;
}

/// Um SSID na Central: quantos aparelhos, quantos pedem atenção e em quais
/// APs ele está.
@immutable
class WifiSsidSummary {
  const WifiSsidSummary({
    required this.ssid,
    required this.clients,
    required this.attention,
    required this.apCount,
  });

  final String ssid;
  final int clients;
  final int attention;
  final int apCount;
}

/// Saúdes que não pedem nada do operador.
const Set<String> _healthyStates = <String>{'healthy', 'power_save'};

/// Os SSIDs com aparelhos conectados, do mais cheio para o mais vazio.
List<WifiSsidSummary> wifiSsidSummaries(Iterable<WifiStationRow> rows) {
  final clients = <String, int>{};
  final attention = <String, int>{};
  final aps = <String, Set<int>>{};
  for (final row in rows) {
    final ssid = row.station.ssid;
    if (ssid == null || ssid.isEmpty) continue;
    clients[ssid] = (clients[ssid] ?? 0) + 1;
    if (!_healthyStates.contains(row.station.health)) {
      attention[ssid] = (attention[ssid] ?? 0) + 1;
    }
    (aps[ssid] ??= <int>{}).add(row.deviceId);
  }
  final list = <WifiSsidSummary>[
    for (final entry in clients.entries)
      WifiSsidSummary(
        ssid: entry.key,
        clients: entry.value,
        attention: attention[entry.key] ?? 0,
        apCount: aps[entry.key]?.length ?? 0,
      ),
  ];
  list.sort((a, b) {
    final byClients = b.clients.compareTo(a.clients);
    return byClients != 0 ? byClients : a.ssid.compareTo(b.ssid);
  });
  return list;
}

/// A linha atual do aparelho [mac] (ele pode ter trocado de AP desde que o
/// painel abriu); `null` quando nenhum AP o enxerga mais.
WifiStationRow? wifiLiveRow(Iterable<WifiStationRow> rows, String mac) {
  final wanted = mac.toLowerCase();
  return rows.where((r) => r.station.mac.toLowerCase() == wanted).firstOrNull;
}

/// A taxa do AP para o aparelho como evidência de distância ("MCS 9 · Wi-Fi 5").
String? wifiDownlinkLabel(WifiStationModel station) {
  final mcs = station.mcs;
  if (mcs == null) return null;
  final generation = switch (station.txPhy) {
    'ht' => 'Wi-Fi 4',
    'vht' => 'Wi-Fi 5',
    'he' => 'Wi-Fi 6',
    'eht' => 'Wi-Fi 7',
    _ => null,
  };
  return generation == null ? 'MCS $mcs' : 'MCS $mcs · $generation';
}

/// Opções de bloqueio da desconexão, em segundos, com o rótulo da tela.
const List<(int, String)> wifiDisconnectBanOptions = <(int, String)>[
  (0, 'Pode reconectar na hora'),
  (60, 'Bloquear por 1 minuto'),
  (300, 'Bloquear por 5 minutos'),
  (3600, 'Bloquear por 1 hora'),
  (86400, 'Bloquear por 24 horas'),
];

/// Qualidade do sinal, com o "crítico" que o servidor também manda.
String wifiGradeLabel(String? grade) => wifiSignalGradeLabel(grade);

/// O nome do aparelho vigiado e onde ele está.
String wifiWatchedLabel(WifiWatchedClientModel client) {
  final where = switch (client.state) {
    'connected' || 'online' => client.deviceName,
    'pending' => 'aguardando',
    _ => 'fora do Wi-Fi',
  };
  return where == null ? client.name : '${client.name} · $where';
}
