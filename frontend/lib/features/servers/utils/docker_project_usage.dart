import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/utils/docker_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/stacked_usage.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Cálculos puros de consumo por container e agregação por projeto Docker
/// (participação no projeto, sparklines SSE, séries empilhadas e ranking).

/// Tom semântico por limiar de uso percentual (CPU/RAM).
SemanticTone usageThresholdTone(
  double percent, {
  SemanticTone normal = SemanticTone.primary,
  double warningAt = 65,
  double errorAt = 85,
}) {
  if (!percent.isFinite || percent <= 0) return normal;
  if (percent >= errorAt) return SemanticTone.error;
  if (percent >= warningAt) return SemanticTone.warning;
  return normal;
}

/// Participação percentual (`0..100`) de um container no total do projeto.
double containerProjectShare(num value, num projectTotal) {
  final v = value.toDouble();
  final total = projectTotal.toDouble();
  if (!v.isFinite || !total.isFinite || v <= 0 || total <= 0) return 0;
  return ((v / total) * 100).clamp(0.0, 100.0);
}

/// Razão normalizada (`0..1`) para barra visual de CPU (base 100% = 1 vCPU).
double cpuBarProgress(double cpuPercent) {
  if (!cpuPercent.isFinite || cpuPercent <= 0) return 0;
  return (cpuPercent / 100.0).clamp(0.0, 1.0);
}

/// Métricas resolvidas para a barra visual de RAM de um container.
@immutable
class MemoryBarMetrics {
  const MemoryBarMetrics({
    required this.usageBytes,
    required this.referenceBytes,
    required this.percentOfReference,
    required this.hasDedicatedLimit,
  });

  final int usageBytes;
  final int referenceBytes;
  final double? percentOfReference;
  final bool hasDedicatedLimit;

  double get progress => percentOfReference != null
      ? (percentOfReference! / 100.0).clamp(0.0, 1.0)
      : 0;
}

/// Resolve a referência de memória do container:
/// prefere `limitBytes` da Engine/cgroup; na ausência, cai para `hostMemoryBytes`.
MemoryBarMetrics resolveMemoryBarMetrics({
  required int usageBytes,
  required int limitBytes,
  required int hostMemoryBytes,
  double? reportedPercent,
}) {
  final safeUsage = math.max(0, usageBytes);
  final safeLimit = math.max(0, limitBytes);
  final safeHost = math.max(0, hostMemoryBytes);

  final hasUsableLimit =
      safeLimit > 0 && (safeHost == 0 || safeLimit <= safeHost);
  final reference = hasUsableLimit ? safeLimit : safeHost;
  final hasDedicatedLimit =
      hasUsableLimit && (safeHost == 0 || safeLimit < safeHost);

  double? pct;
  if (reference > 0) {
    pct = ((safeUsage / reference) * 100.0).clamp(0.0, 100.0);
  } else if (reportedPercent != null &&
      reportedPercent.isFinite &&
      reportedPercent >= 0) {
    pct = reportedPercent.clamp(0.0, 100.0);
  }

  return MemoryBarMetrics(
    usageBytes: safeUsage,
    referenceBytes: reference,
    percentOfReference: pct,
    hasDedicatedLimit: hasDedicatedLimit,
  );
}

/// Extrai os últimos [maxPoints] valores de CPU de [containerId] do buffer SSE.
List<double> containerCpuSparkline(
  List<DockerAggregateSample> history,
  String containerId, {
  int maxPoints = 20,
}) {
  if (history.isEmpty || containerId.isEmpty || maxPoints <= 0) {
    return const <double>[];
  }
  final values = <double>[];
  for (final sample in history) {
    final v = sample.cpuByContainer[containerId];
    if (v != null && v.isFinite) {
      values.add(math.max(0.0, v));
    }
  }
  if (values.length <= maxPoints) return List<double>.unmodifiable(values);
  return List<double>.unmodifiable(values.sublist(values.length - maxPoints));
}

/// Extrai os últimos [maxPoints] valores de RAM (bytes) de [containerId] do buffer SSE.
List<double> containerMemorySparkline(
  List<DockerAggregateSample> history,
  String containerId, {
  int maxPoints = 20,
}) {
  if (history.isEmpty || containerId.isEmpty || maxPoints <= 0) {
    return const <double>[];
  }
  final values = <double>[];
  for (final sample in history) {
    final v = sample.memoryByContainer[containerId];
    if (v != null && v >= 0) {
      values.add(v.toDouble());
    }
  }
  if (values.length <= maxPoints) return List<double>.unmodifiable(values);
  return List<double>.unmodifiable(values.sublist(values.length - maxPoints));
}

enum ProjectUsageSortKey { cpu, memory, network }

@immutable
class ProjectContainerUsageStats {
  const ProjectContainerUsageStats({
    required this.id,
    required this.name,
    required this.state,
    required this.cpuCurrent,
    required this.cpuAvg,
    required this.cpuPeak,
    required this.cpuSharePercent,
    required this.memoryCurrentBytes,
    required this.memoryAvgBytes,
    required this.memoryPeakBytes,
    required this.memorySharePercent,
    required this.netRxBytes,
    required this.netTxBytes,
    required this.sampleCount,
  });

  final String id;
  final String name;
  final String state;
  final double cpuCurrent;
  final double cpuAvg;
  final double cpuPeak;
  final double cpuSharePercent;
  final int memoryCurrentBytes;
  final int memoryAvgBytes;
  final int memoryPeakBytes;
  final double memorySharePercent;
  final int netRxBytes;
  final int netTxBytes;
  final int sampleCount;

  int get netTotalBytes => netRxBytes + netTxBytes;
}

@immutable
class ProjectUsageSeries {
  const ProjectUsageSeries({
    required this.cpuSamples,
    required this.memorySamples,
    required this.networkRxSamples,
    required this.networkTxSamples,
    required this.labels,
    required this.stats,
    required this.totalCpuCurrent,
    required this.totalCpuAvg,
    required this.totalCpuPeak,
    required this.totalMemoryCurrentBytes,
    required this.totalMemoryAvgBytes,
    required this.totalMemoryPeakBytes,
    required this.totalNetRxBytes,
    required this.totalNetTxBytes,
    required this.spanMs,
  });

  final List<UsageSample> cpuSamples;
  final List<UsageSample> memorySamples;
  final List<UsageSample> networkRxSamples;
  final List<UsageSample> networkTxSamples;
  final Map<String, String> labels;
  final List<ProjectContainerUsageStats> stats;
  final double totalCpuCurrent;
  final double totalCpuAvg;
  final double totalCpuPeak;
  final int totalMemoryCurrentBytes;
  final int totalMemoryAvgBytes;
  final int totalMemoryPeakBytes;
  final int totalNetRxBytes;
  final int totalNetTxBytes;
  final int spanMs;

  bool get isEmpty => cpuSamples.isEmpty && stats.isEmpty;
}

/// Ordena as estatísticas dos containers de um projeto por CPU, RAM ou Rede.
List<ProjectContainerUsageStats> sortProjectContainerStats(
  List<ProjectContainerUsageStats> stats,
  ProjectUsageSortKey sortBy,
) {
  final list = List<ProjectContainerUsageStats>.from(stats);
  list.sort((a, b) {
    final primary = switch (sortBy) {
      ProjectUsageSortKey.cpu =>
        b.cpuCurrent != a.cpuCurrent
            ? b.cpuCurrent.compareTo(a.cpuCurrent)
            : b.cpuAvg.compareTo(a.cpuAvg),
      ProjectUsageSortKey.memory =>
        b.memoryCurrentBytes != a.memoryCurrentBytes
            ? b.memoryCurrentBytes.compareTo(a.memoryCurrentBytes)
            : b.memoryPeakBytes.compareTo(a.memoryPeakBytes),
      ProjectUsageSortKey.network => b.netTotalBytes.compareTo(a.netTotalBytes),
    };
    if (primary != 0) return primary;
    return a.name.toLowerCase().compareTo(b.name.toLowerCase());
  });
  return List<ProjectContainerUsageStats>.unmodifiable(list);
}

/// Calcula o intervalo temporal (`ms`) entre a primeira e a última amostra.
int computeTimeSpanMs(List<String> timestamps) {
  if (timestamps.length < 2) return 0;
  final first = parseDateOrNull(timestamps.first);
  final last = parseDateOrNull(timestamps.last);
  if (first == null || last == null) return 0;
  return math.max(0, last.difference(first).inMilliseconds);
}

/// Compõe séries empilhadas e tabela ranqueada de um projeto a partir do
/// buffer SSE em memória (`DockerAggregateSample`) — ZERO chamadas HTTP.
ProjectUsageSeries buildLiveProjectUsage({
  required List<DockerContainerSummary> containers,
  required List<DockerAggregateSample> history,
  required DockerContainerMetrics? Function(String containerId) metricFor,
}) {
  final containerIds = containers.map((c) => c.id).toSet();
  final labels = <String, String>{
    for (final c in containers) c.id: containerDisplayName(c),
  };

  final cpuSamples = <UsageSample>[];
  final memSamples = <UsageSample>[];
  final rxDeltaSamples = <UsageSample>[];
  final txDeltaSamples = <UsageSample>[];

  final cpuValuesById = <String, List<double>>{};
  final memValuesById = <String, List<int>>{};
  final prevRxById = <String, int>{};
  final prevTxById = <String, int>{};
  final latestRxById = <String, int>{};
  final latestTxById = <String, int>{};

  var totalCpuSum = 0.0;
  var totalCpuPeak = 0.0;
  var totalMemSum = 0.0;
  var totalMemPeak = 0;

  for (final sample in history) {
    final cpuMap = <String, double>{};
    final memMap = <String, double>{};
    final rxDeltaMap = <String, double>{};
    final txDeltaMap = <String, double>{};

    var sampleCpuTotal = 0.0;
    var sampleMemTotal = 0;
    var hasProjectEntry = false;

    for (final id in containerIds) {
      final sampleName = sample.containerNames[id];
      if (sampleName != null && sampleName.isNotEmpty) {
        labels.putIfAbsent(id, () => sampleName);
      }

      final cpu = sample.cpuByContainer[id];
      final mem = sample.memoryByContainer[id];
      final rx = sample.networkRxByContainer[id];
      final tx = sample.networkTxByContainer[id];

      if (cpu != null || mem != null || rx != null || tx != null) {
        hasProjectEntry = true;
      }

      if (cpu != null && cpu.isFinite) {
        final clean = math.max(0.0, cpu);
        cpuMap[id] = clean;
        sampleCpuTotal += clean;
        cpuValuesById.putIfAbsent(id, () => <double>[]).add(clean);
      }
      if (mem != null && mem >= 0) {
        memMap[id] = mem.toDouble();
        sampleMemTotal += mem;
        memValuesById.putIfAbsent(id, () => <int>[]).add(mem);
      }
      if (rx != null && rx >= 0) {
        final prev = prevRxById[id];
        final delta = prev != null && rx >= prev ? rx - prev : 0;
        rxDeltaMap[id] = delta.toDouble();
        prevRxById[id] = rx;
        latestRxById[id] = rx;
      }
      if (tx != null && tx >= 0) {
        final prev = prevTxById[id];
        final delta = prev != null && tx >= prev ? tx - prev : 0;
        txDeltaMap[id] = delta.toDouble();
        prevTxById[id] = tx;
        latestTxById[id] = tx;
      }
    }

    if (!hasProjectEntry) continue;

    cpuSamples.add(UsageSample(time: sample.recordedAt, values: cpuMap));
    memSamples.add(UsageSample(time: sample.recordedAt, values: memMap));
    rxDeltaSamples.add(
      UsageSample(time: sample.recordedAt, values: rxDeltaMap),
    );
    txDeltaSamples.add(
      UsageSample(time: sample.recordedAt, values: txDeltaMap),
    );

    totalCpuSum += sampleCpuTotal;
    if (sampleCpuTotal > totalCpuPeak) totalCpuPeak = sampleCpuTotal;
    totalMemSum += sampleMemTotal;
    if (sampleMemTotal > totalMemPeak) totalMemPeak = sampleMemTotal;
  }

  // Totais atuais a partir do último snapshot de métricas (ou última amostra).
  var totalCpuCurrent = 0.0;
  var totalMemCurrent = 0;
  var totalRx = 0;
  var totalTx = 0;

  final currentCpuById = <String, double>{};
  final currentMemById = <String, int>{};
  final currentRxById = <String, int>{};
  final currentTxById = <String, int>{};

  for (final c in containers) {
    final m = metricFor(c.id);
    final cpuHist = cpuValuesById[c.id];
    final memHist = memValuesById[c.id];

    // Parado não consome nada: o último valor da janela só vale para o
    // container ligado cuja coleta falhou nesta amostra.
    final active = isContainerActive(c.state);
    final cpuNow = !active
        ? 0.0
        : m != null
        ? math.max(0.0, m.cpu.usagePercent)
        : (cpuHist != null && cpuHist.isNotEmpty ? cpuHist.last : 0.0);
    final memNow = !active
        ? 0
        : m != null
        ? math.max(0, m.memory.usageBytes)
        : (memHist != null && memHist.isNotEmpty ? memHist.last : 0);
    final rxNow = m != null
        ? math.max(0, m.network.receivedBytes)
        : (latestRxById[c.id] ?? 0);
    final txNow = m != null
        ? math.max(0, m.network.transmittedBytes)
        : (latestTxById[c.id] ?? 0);

    currentCpuById[c.id] = cpuNow;
    currentMemById[c.id] = memNow;
    currentRxById[c.id] = rxNow;
    currentTxById[c.id] = txNow;

    totalCpuCurrent += cpuNow;
    totalMemCurrent += memNow;
    totalRx += rxNow;
    totalTx += txNow;
  }

  final stats = containers
      .map((c) {
        final cpuHist = cpuValuesById[c.id] ?? const <double>[];
        final memHist = memValuesById[c.id] ?? const <int>[];
        final cpuNow = currentCpuById[c.id] ?? 0.0;
        final memNow = currentMemById[c.id] ?? 0;

        final cpuAvg = cpuHist.isEmpty
            ? cpuNow
            : cpuHist.reduce((a, b) => a + b) / cpuHist.length;
        final cpuPeak = cpuHist.isEmpty
            ? cpuNow
            : math.max(cpuNow, cpuHist.reduce(math.max));

        final memAvg = memHist.isEmpty
            ? memNow
            : (memHist.reduce((a, b) => a + b) / memHist.length).round();
        final memPeak = memHist.isEmpty
            ? memNow
            : math.max(memNow, memHist.reduce(math.max));

        return ProjectContainerUsageStats(
          id: c.id,
          name: containerDisplayName(c),
          state: c.state,
          cpuCurrent: cpuNow,
          cpuAvg: cpuAvg,
          cpuPeak: cpuPeak,
          cpuSharePercent: containerProjectShare(cpuNow, totalCpuCurrent),
          memoryCurrentBytes: memNow,
          memoryAvgBytes: memAvg,
          memoryPeakBytes: memPeak,
          memorySharePercent: containerProjectShare(memNow, totalMemCurrent),
          netRxBytes: currentRxById[c.id] ?? 0,
          netTxBytes: currentTxById[c.id] ?? 0,
          sampleCount: math.max(cpuHist.length, memHist.length),
        );
      })
      .toList(growable: false);

  final sampleCount = cpuSamples.length;
  final effectiveCpuPeak = math.max(totalCpuPeak, totalCpuCurrent);
  final effectiveMemPeak = math.max(totalMemPeak, totalMemCurrent);

  return ProjectUsageSeries(
    cpuSamples: List<UsageSample>.unmodifiable(cpuSamples),
    memorySamples: List<UsageSample>.unmodifiable(memSamples),
    networkRxSamples: List<UsageSample>.unmodifiable(rxDeltaSamples),
    networkTxSamples: List<UsageSample>.unmodifiable(txDeltaSamples),
    labels: Map<String, String>.unmodifiable(labels),
    stats: sortProjectContainerStats(stats, ProjectUsageSortKey.cpu),
    totalCpuCurrent: totalCpuCurrent,
    totalCpuAvg: sampleCount > 0 ? totalCpuSum / sampleCount : totalCpuCurrent,
    totalCpuPeak: effectiveCpuPeak,
    totalMemoryCurrentBytes: totalMemCurrent,
    totalMemoryAvgBytes: sampleCount > 0
        ? (totalMemSum / sampleCount).round()
        : totalMemCurrent,
    totalMemoryPeakBytes: effectiveMemPeak,
    totalNetRxBytes: totalRx,
    totalNetTxBytes: totalTx,
    spanMs: computeTimeSpanMs(
      cpuSamples.map((s) => s.time).toList(growable: false),
    ),
  );
}

/// Compõe séries empilhadas e tabela ranqueada de um projeto a partir do
/// histórico persistido por container (`GET .../history/containers/{name}`).
ProjectUsageSeries buildHistoricalProjectUsage({
  required List<DockerContainerSummary> containers,
  required Map<String, List<ContainerHistoryPoint>> historyByName,
}) {
  final containerByName = <String, DockerContainerSummary>{
    for (final c in containers) containerDisplayName(c): c,
  };
  final names = <String>{
    ...containerByName.keys,
    ...historyByName.keys,
  }.toList()..sort((a, b) => a.toLowerCase().compareTo(b.toLowerCase()));

  final labels = <String, String>{for (final name in names) name: name};

  // União ordenada de todos os buckets temporais presentes no projeto.
  final timestampSet = <String>{};
  final pointIndexByName = <String, Map<String, ContainerHistoryPoint>>{};

  for (final name in names) {
    final pts = historyByName[name] ?? const <ContainerHistoryPoint>[];
    final byAt = <String, ContainerHistoryPoint>{};
    for (final pt in pts) {
      if (pt.at.isEmpty) continue;
      timestampSet.add(pt.at);
      byAt[pt.at] = pt;
    }
    pointIndexByName[name] = byAt;
  }

  final sortedTimestamps = timestampSet.toList()
    ..sort((a, b) {
      final da = parseDateOrNull(a);
      final db = parseDateOrNull(b);
      if (da != null && db != null) return da.compareTo(db);
      return a.compareTo(b);
    });

  final cpuSamples = <UsageSample>[];
  final memSamples = <UsageSample>[];
  final rxSamples = <UsageSample>[];
  final txSamples = <UsageSample>[];

  var totalCpuSum = 0.0;
  var totalCpuPeak = 0.0;
  var totalMemSum = 0.0;
  var totalMemPeak = 0;

  for (final at in sortedTimestamps) {
    final cpuMap = <String, double>{};
    final memMap = <String, double>{};
    final rxMap = <String, double>{};
    final txMap = <String, double>{};

    var bucketCpuAvg = 0.0;
    var bucketCpuPeak = 0.0;
    var bucketMemAvg = 0;
    var bucketMemPeak = 0;

    for (final name in names) {
      final pt = pointIndexByName[name]?[at];
      if (pt == null) continue;
      final cpuAvg = pt.cpuAvg.isFinite ? math.max(0.0, pt.cpuAvg) : 0.0;
      final cpuMax = pt.cpuMax.isFinite ? math.max(0.0, pt.cpuMax) : cpuAvg;
      final memAvg = math.max(0, pt.memoryAvg);
      final memMax = math.max(memAvg, pt.memoryMax);
      final rx = math.max(0, pt.netRxBytes);
      final tx = math.max(0, pt.netTxBytes);

      cpuMap[name] = cpuAvg;
      memMap[name] = memAvg.toDouble();
      rxMap[name] = rx.toDouble();
      txMap[name] = tx.toDouble();

      bucketCpuAvg += cpuAvg;
      bucketCpuPeak += cpuMax;
      bucketMemAvg += memAvg;
      bucketMemPeak += memMax;
    }

    cpuSamples.add(UsageSample(time: at, values: cpuMap));
    memSamples.add(UsageSample(time: at, values: memMap));
    rxSamples.add(UsageSample(time: at, values: rxMap));
    txSamples.add(UsageSample(time: at, values: txMap));

    totalCpuSum += bucketCpuAvg;
    if (bucketCpuPeak > totalCpuPeak) totalCpuPeak = bucketCpuPeak;
    totalMemSum += bucketMemAvg;
    if (bucketMemPeak > totalMemPeak) totalMemPeak = bucketMemPeak;
  }

  // Estatísticas individuais por container no período.
  var sumCpuAvgForShare = 0.0;
  var sumMemAvgForShare = 0;
  var totalNetRx = 0;
  var totalNetTx = 0;

  final rawStats =
      <
        ({
          String name,
          String state,
          double cpuCurrent,
          double cpuAvg,
          double cpuPeak,
          int memCurrent,
          int memAvg,
          int memPeak,
          int netRx,
          int netTx,
          int count,
        })
      >[];

  for (final name in names) {
    final pts = historyByName[name] ?? const <ContainerHistoryPoint>[];
    final state = containerByName[name]?.state ?? 'unknown';
    if (pts.isEmpty) {
      rawStats.add((
        name: name,
        state: state,
        cpuCurrent: 0,
        cpuAvg: 0,
        cpuPeak: 0,
        memCurrent: 0,
        memAvg: 0,
        memPeak: 0,
        netRx: 0,
        netTx: 0,
        count: 0,
      ));
      continue;
    }

    var cpuSum = 0.0;
    var cpuPeak = 0.0;
    var memSum = 0;
    var memPeak = 0;
    var rxSum = 0;
    var txSum = 0;

    for (final pt in pts) {
      final cAvg = pt.cpuAvg.isFinite ? math.max(0.0, pt.cpuAvg) : 0.0;
      final cMax = pt.cpuMax.isFinite ? math.max(0.0, pt.cpuMax) : cAvg;
      final mAvg = math.max(0, pt.memoryAvg);
      final mMax = math.max(mAvg, pt.memoryMax);
      cpuSum += cAvg;
      if (cMax > cpuPeak) cpuPeak = cMax;
      memSum += mAvg;
      if (mMax > memPeak) memPeak = mMax;
      rxSum += math.max(0, pt.netRxBytes);
      txSum += math.max(0, pt.netTxBytes);
    }

    final last = pts.last;
    final cpuAvg = cpuSum / pts.length;
    final memAvg = (memSum / pts.length).round();

    sumCpuAvgForShare += cpuAvg;
    sumMemAvgForShare += memAvg;
    totalNetRx += rxSum;
    totalNetTx += txSum;

    rawStats.add((
      name: name,
      state: state,
      cpuCurrent: last.cpuAvg.isFinite ? math.max(0.0, last.cpuAvg) : 0.0,
      cpuAvg: cpuAvg,
      cpuPeak: cpuPeak,
      memCurrent: math.max(0, last.memoryAvg),
      memAvg: memAvg,
      memPeak: memPeak,
      netRx: rxSum,
      netTx: txSum,
      count: pts.length,
    ));
  }

  final stats = rawStats
      .map((s) {
        return ProjectContainerUsageStats(
          id: s.name,
          name: s.name,
          state: s.state,
          cpuCurrent: s.cpuCurrent,
          cpuAvg: s.cpuAvg,
          cpuPeak: s.cpuPeak,
          cpuSharePercent: containerProjectShare(s.cpuAvg, sumCpuAvgForShare),
          memoryCurrentBytes: s.memCurrent,
          memoryAvgBytes: s.memAvg,
          memoryPeakBytes: s.memPeak,
          memorySharePercent: containerProjectShare(
            s.memAvg,
            sumMemAvgForShare,
          ),
          netRxBytes: s.netRx,
          netTxBytes: s.netTx,
          sampleCount: s.count,
        );
      })
      .toList(growable: false);

  final totalCpuCurrent = cpuSamples.isEmpty
      ? 0.0
      : cpuSamples.last.values.values.fold<double>(0.0, (a, b) => a + b);
  final totalMemCurrent = memSamples.isEmpty
      ? 0
      : memSamples.last.values.values
            .fold<double>(0.0, (a, b) => a + b)
            .round();

  final bucketCount = sortedTimestamps.length;

  return ProjectUsageSeries(
    cpuSamples: List<UsageSample>.unmodifiable(cpuSamples),
    memorySamples: List<UsageSample>.unmodifiable(memSamples),
    networkRxSamples: List<UsageSample>.unmodifiable(rxSamples),
    networkTxSamples: List<UsageSample>.unmodifiable(txSamples),
    labels: Map<String, String>.unmodifiable(labels),
    stats: sortProjectContainerStats(stats, ProjectUsageSortKey.cpu),
    totalCpuCurrent: totalCpuCurrent,
    totalCpuAvg: bucketCount > 0 ? totalCpuSum / bucketCount : 0.0,
    totalCpuPeak: totalCpuPeak,
    totalMemoryCurrentBytes: totalMemCurrent,
    totalMemoryAvgBytes: bucketCount > 0
        ? (totalMemSum / bucketCount).round()
        : 0,
    totalMemoryPeakBytes: totalMemPeak,
    totalNetRxBytes: totalNetRx,
    totalNetTxBytes: totalNetTx,
    spanMs: computeTimeSpanMs(sortedTimestamps),
  );
}
