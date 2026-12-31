import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_target_models.dart';

/// Capacidades de telemetria reportadas no snapshot de tráfego (`monitoramento_trafego.md §6.2`).
@immutable
class FirewallTrafficCapabilities {
  const FirewallTrafficCapabilities({
    this.conntrackAccounting = false,
    this.ruleCounters = true,
    this.syslogDrops = false,
    this.trafficFlow = false,
    this.nlbwmon = false,
    this.geoip = false,
    this.fasttrackActive = false,
  });

  final bool conntrackAccounting;
  final bool ruleCounters;
  final bool syslogDrops;
  final bool trafficFlow;
  final bool nlbwmon;
  final bool geoip;
  final bool fasttrackActive;

  factory FirewallTrafficCapabilities.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficCapabilities(
      conntrackAccounting: parseBool(json['conntrackAccounting']),
      ruleCounters: parseBool(json['ruleCounters'], fallback: true),
      syslogDrops: parseBool(json['syslogDrops']),
      trafficFlow: parseBool(json['trafficFlow']),
      nlbwmon: parseBool(json['nlbwmon']),
      geoip: parseBool(json['geoip']),
      fasttrackActive: parseBool(json['fasttrackActive']),
    );
  }
}

/// Totais consolidados de uma janela de tráfego.
@immutable
class FirewallTrafficTotals {
  const FirewallTrafficTotals({
    this.allowedBps = 0,
    this.allowedPps = 0,
    this.blockedPps = 0,
    this.activeConns = 0,
    this.conntrackUsagePct,
    this.estimatedBytes = false,
  });

  final double allowedBps;
  final double allowedPps;
  final double blockedPps;
  final int activeConns;
  final double? conntrackUsagePct;
  final bool estimatedBytes;

  factory FirewallTrafficTotals.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficTotals(
      allowedBps: parseDoubleOrNull(json['allowedBps']) ?? 0,
      allowedPps: parseDoubleOrNull(json['allowedPps']) ?? 0,
      blockedPps: parseDoubleOrNull(json['blockedPps']) ?? 0,
      activeConns: parseIntOrNull(json['activeConns']) ?? 0,
      conntrackUsagePct: parseDoubleOrNull(json['conntrackUsagePct']),
      estimatedBytes: parseBool(json['estimatedBytes']),
    );
  }
}

/// Nó do grafo/Sankey de 4 colunas (`internet | edge | zone | host`).
@immutable
class FirewallTrafficNode {
  const FirewallTrafficNode({
    required this.id,
    required this.label,
    required this.kind,
    this.zoneId,
    this.zoneRole,
    this.ip,
    this.deviceId,
    this.inBps = 0,
    this.outBps = 0,
    this.blockedPps = 0,
  });

  final String id;
  final String label;

  /// `internet | edge | zone | host`
  final String kind;
  final String? zoneId;
  final String? zoneRole;
  final String? ip;
  final int? deviceId;
  final double inBps;
  final double outBps;
  final double blockedPps;

  factory FirewallTrafficNode.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficNode(
      id: (json['id'] ?? '').toString(),
      label: (json['label'] ?? json['id'] ?? '').toString(),
      kind: (json['kind'] ?? 'host').toString(),
      zoneId: json['zoneId']?.toString(),
      zoneRole: json['zoneRole']?.toString(),
      ip: json['ip']?.toString(),
      deviceId: parseIntOrNull(json['deviceId']),
      inBps: parseDoubleOrNull(json['inBps']) ?? 0,
      outBps: parseDoubleOrNull(json['outBps']) ?? 0,
      blockedPps: parseDoubleOrNull(json['blockedPps']) ?? 0,
    );
  }
}

/// Fluxo agregado no Top-40 do SSE ou na lista paginada de conexões.
@immutable
class FirewallTrafficFlow {
  const FirewallTrafficFlow({
    required this.id,
    required this.srcNodeId,
    required this.dstNodeId,
    this.srcZone,
    this.dstZone,
    required this.srcIp,
    required this.dstIp,
    this.dstPort,
    this.proto = 'tcp',
    this.verdict = 'allow',
    this.natTarget,
    this.ruleId,
    this.bps = 0,
    this.pps = 0,
    this.conns = 0,
    this.blockedHits = 0,
    this.country,
    this.asn,
    this.asnOrg,
  });

  final String id;
  final String srcNodeId;
  final String dstNodeId;
  final String? srcZone;
  final String? dstZone;
  final String srcIp;
  final String dstIp;
  final int? dstPort;
  final String proto;

  /// `allow | drop | reject | nat`
  final String verdict;
  final String? natTarget;
  final String? ruleId;
  final double bps;
  final double pps;
  final int conns;
  final int blockedHits;
  final String? country;
  final int? asn;
  final String? asnOrg;

  bool get isBlocked => verdict == 'drop' || verdict == 'reject';
  bool get isNat => verdict == 'nat';

  factory FirewallTrafficFlow.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficFlow(
      id: (json['id'] ?? '').toString(),
      srcNodeId: (json['srcNodeId'] ?? '').toString(),
      dstNodeId: (json['dstNodeId'] ?? '').toString(),
      srcZone: json['srcZone']?.toString(),
      dstZone: json['dstZone']?.toString(),
      srcIp: (json['srcIp'] ?? '').toString(),
      dstIp: (json['dstIp'] ?? '').toString(),
      dstPort: parseIntOrNull(json['dstPort']),
      proto: (json['proto'] ?? 'tcp').toString(),
      verdict: (json['verdict'] ?? 'allow').toString(),
      natTarget: json['natTarget']?.toString(),
      ruleId: json['ruleId']?.toString(),
      bps: parseDoubleOrNull(json['bps']) ?? 0,
      pps: parseDoubleOrNull(json['pps']) ?? 0,
      conns: parseIntOrNull(json['conns']) ?? 0,
      blockedHits: parseIntOrNull(json['blockedHits']) ?? 0,
      country: json['country']?.toString(),
      asn: parseIntOrNull(json['asn']),
      asnOrg: (json['asnOrg'] ?? json['asOrg'])?.toString(),
    );
  }
}

/// Resumo de fluxos agregados fora do Top-40 (`overflow`).
@immutable
class FirewallTrafficOverflow {
  const FirewallTrafficOverflow({
    this.otherFlowsCount = 0,
    this.otherAllowedBps = 0,
    this.otherBlockedPps = 0,
  });

  final int otherFlowsCount;
  final double otherAllowedBps;
  final double otherBlockedPps;

  bool get hasOverflow => otherFlowsCount > 0;

  factory FirewallTrafficOverflow.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficOverflow(
      otherFlowsCount: parseIntOrNull(json['otherFlowsCount']) ?? 0,
      otherAllowedBps: parseDoubleOrNull(json['otherAllowedBps']) ?? 0,
      otherBlockedPps: parseDoubleOrNull(json['otherBlockedPps']) ?? 0,
    );
  }
}

/// Ponto da série temporal de tráfego (`series[]` / `point`).
@immutable
class FirewallTrafficPoint {
  const FirewallTrafficPoint({
    required this.ts,
    this.allowedBps = 0,
    this.blockedPps = 0,
    this.activeConns = 0,
  });

  final String ts;
  final double allowedBps;
  final double blockedPps;
  final int activeConns;

  double? get timestampMs =>
      DateTime.tryParse(ts)?.millisecondsSinceEpoch.toDouble();

  factory FirewallTrafficPoint.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficPoint(
      ts: (json['ts'] ?? json['bucketAt'] ?? '').toString(),
      allowedBps: parseDoubleOrNull(json['allowedBps']) ?? 0,
      blockedPps: parseDoubleOrNull(json['blockedPps']) ?? 0,
      activeConns: parseIntOrNull(json['activeConns']) ?? 0,
    );
  }
}

/// Snapshot inicial SSE `firewall:traffic_snapshot`.
@immutable
class FirewallTrafficSnapshot {
  const FirewallTrafficSnapshot({
    required this.targetId,
    this.targetName = '',
    this.driverKind = FirewallDriverKind.debianNftables,
    this.collectedAt,
    this.sampleIntervalMs = 2000,
    this.windowMs = 10000,
    this.capabilities = const FirewallTrafficCapabilities(),
    this.totals = const FirewallTrafficTotals(),
    this.nodes = const <FirewallTrafficNode>[],
    this.flows = const <FirewallTrafficFlow>[],
    this.overflow = const FirewallTrafficOverflow(),
    this.series = const <FirewallTrafficPoint>[],
    this.seq = 0,
  });

  final int targetId;
  final String targetName;
  final FirewallDriverKind driverKind;
  final String? collectedAt;
  final int sampleIntervalMs;
  final int windowMs;
  final FirewallTrafficCapabilities capabilities;
  final FirewallTrafficTotals totals;
  final List<FirewallTrafficNode> nodes;
  final List<FirewallTrafficFlow> flows;
  final FirewallTrafficOverflow overflow;
  final List<FirewallTrafficPoint> series;
  final int seq;

  factory FirewallTrafficSnapshot.fromJson(Map<String, dynamic> json) {
    final rawCaps = json['capabilities'];
    final rawTotals = json['totals'];
    final rawOverflow = json['overflow'];
    return FirewallTrafficSnapshot(
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      targetName: (json['targetName'] ?? '').toString(),
      driverKind: FirewallDriverKind.fromWire(json['driverKind']),
      collectedAt: json['collectedAt']?.toString(),
      sampleIntervalMs: parseIntOrNull(json['sampleIntervalMs']) ?? 2000,
      windowMs: parseIntOrNull(json['windowMs']) ?? 10000,
      capabilities: rawCaps is Map
          ? FirewallTrafficCapabilities.fromJson(asJsonMap(rawCaps))
          : const FirewallTrafficCapabilities(),
      totals: rawTotals is Map
          ? FirewallTrafficTotals.fromJson(asJsonMap(rawTotals))
          : const FirewallTrafficTotals(),
      nodes: asJsonList(json['nodes'], FirewallTrafficNode.fromJson),
      flows: asJsonList(json['flows'], FirewallTrafficFlow.fromJson),
      overflow: rawOverflow is Map
          ? FirewallTrafficOverflow.fromJson(asJsonMap(rawOverflow))
          : const FirewallTrafficOverflow(),
      series: asJsonList(json['series'], FirewallTrafficPoint.fromJson),
      seq: parseIntOrNull(json['seq']) ?? 0,
    );
  }

  FirewallTrafficSnapshot applyFrame(
    FirewallTrafficFrame frame, {
    int maxSeriesPoints = 30,
  }) {
    final nextSeries = <FirewallTrafficPoint>[
      ...series,
      if (frame.point != null) frame.point!,
    ];
    final trimmedSeries = nextSeries.length > maxSeriesPoints
        ? nextSeries.sublist(nextSeries.length - maxSeriesPoints)
        : nextSeries;
    return FirewallTrafficSnapshot(
      targetId: targetId,
      targetName: targetName,
      driverKind: driverKind,
      collectedAt: frame.point?.ts ?? collectedAt,
      sampleIntervalMs: frame.sampleIntervalMs,
      windowMs: frame.windowMs,
      capabilities: capabilities,
      totals: frame.totals,
      nodes: frame.nodes.isEmpty ? nodes : frame.nodes,
      flows: frame.flows,
      overflow: frame.overflow,
      series: List<FirewallTrafficPoint>.unmodifiable(trimmedSeries),
      seq: frame.seq,
    );
  }
}

/// Frame efêmero SSE `firewall:traffic_frame`.
@immutable
class FirewallTrafficFrame {
  const FirewallTrafficFrame({
    required this.targetId,
    required this.seq,
    this.sampleIntervalMs = 2000,
    this.windowMs = 10000,
    this.totals = const FirewallTrafficTotals(),
    this.nodes = const <FirewallTrafficNode>[],
    this.flows = const <FirewallTrafficFlow>[],
    this.overflow = const FirewallTrafficOverflow(),
    this.point,
  });

  final int targetId;
  final int seq;
  final int sampleIntervalMs;
  final int windowMs;
  final FirewallTrafficTotals totals;
  final List<FirewallTrafficNode> nodes;
  final List<FirewallTrafficFlow> flows;
  final FirewallTrafficOverflow overflow;
  final FirewallTrafficPoint? point;

  factory FirewallTrafficFrame.fromJson(Map<String, dynamic> json) {
    final rawTotals = json['totals'];
    final rawOverflow = json['overflow'];
    final rawPoint = json['point'];
    return FirewallTrafficFrame(
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      seq: parseIntOrNull(json['seq']) ?? 0,
      sampleIntervalMs: parseIntOrNull(json['sampleIntervalMs']) ?? 2000,
      windowMs: parseIntOrNull(json['windowMs']) ?? 10000,
      totals: rawTotals is Map
          ? FirewallTrafficTotals.fromJson(asJsonMap(rawTotals))
          : const FirewallTrafficTotals(),
      nodes: asJsonList(json['nodes'], FirewallTrafficNode.fromJson),
      flows: asJsonList(json['flows'], FirewallTrafficFlow.fromJson),
      overflow: rawOverflow is Map
          ? FirewallTrafficOverflow.fromJson(asJsonMap(rawOverflow))
          : const FirewallTrafficOverflow(),
      point: rawPoint is Map
          ? FirewallTrafficPoint.fromJson(asJsonMap(rawPoint))
          : null,
    );
  }
}

/// Série histórica sob demanda (`GET /api/firewall/targets/{id}/traffic/history`).
@immutable
class FirewallTrafficHistoryResponse {
  const FirewallTrafficHistoryResponse({
    required this.targetId,
    required this.granularity,
    this.points = const <FirewallTrafficPoint>[],
  });

  final int targetId;
  final String granularity;
  final List<FirewallTrafficPoint> points;

  factory FirewallTrafficHistoryResponse.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficHistoryResponse(
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      granularity: (json['granularity'] ?? '1m').toString(),
      points: asJsonList(
        json['points'] ?? json['series'] ?? json['data'],
        FirewallTrafficPoint.fromJson,
      ),
    );
  }
}

/// Item de ranking sob demanda (`GET /api/firewall/targets/{id}/traffic/top`).
@immutable
class FirewallTrafficTopEntry {
  const FirewallTrafficTopEntry({
    required this.key,
    required this.label,
    this.bytes = 0,
    this.bps = 0,
    this.packets = 0,
    this.blockedHits = 0,
    this.conns = 0,
    this.country,
    this.asn,
    this.asnOrg,
  });

  final String key;
  final String label;
  final int bytes;
  final double bps;
  final int packets;
  final int blockedHits;
  final int conns;
  final String? country;
  final int? asn;
  final String? asnOrg;

  factory FirewallTrafficTopEntry.fromJson(Map<String, dynamic> json) {
    return FirewallTrafficTopEntry(
      key: (json['key'] ?? json['ip'] ?? json['ruleId'] ?? '').toString(),
      label: (json['label'] ?? json['key'] ?? json['ip'] ?? '').toString(),
      bytes: parseIntOrNull(json['bytes']) ?? 0,
      bps: parseDoubleOrNull(json['bps']) ?? 0,
      packets: parseIntOrNull(json['packets']) ?? 0,
      blockedHits: parseIntOrNull(json['blockedHits']) ?? 0,
      conns: parseIntOrNull(json['conns']) ?? 0,
      country: json['country']?.toString(),
      asn: parseIntOrNull(json['asn']),
      asnOrg: (json['asnOrg'] ?? json['asOrg'])?.toString(),
    );
  }
}

/// Página de conexões completas sob demanda (`GET /api/firewall/targets/{id}/traffic/connections`).
@immutable
class FirewallConnectionsPage {
  const FirewallConnectionsPage({
    this.items = const <FirewallTrafficFlow>[],
    this.page = 1,
    this.limit = 50,
    this.total = 0,
  });

  final List<FirewallTrafficFlow> items;
  final int page;
  final int limit;
  final int total;

  bool get hasMore => page * limit < total;

  factory FirewallConnectionsPage.fromJson(Map<String, dynamic> json) {
    final meta = json['meta'] is Map
        ? asJsonMap(json['meta'])
        : const <String, dynamic>{};
    return FirewallConnectionsPage(
      items: asJsonList(
        json['data'] ?? json['items'],
        FirewallTrafficFlow.fromJson,
      ),
      page:
          parseIntOrNull(
            meta['currentPage'] ??
                meta['page'] ??
                json['currentPage'] ??
                json['page'],
          ) ??
          1,
      limit:
          parseIntOrNull(
            meta['perPage'] ??
                meta['limit'] ??
                json['perPage'] ??
                json['limit'],
          ) ??
          50,
      total: parseIntOrNull(meta['total'] ?? json['total']) ?? 0,
    );
  }
}

/// Acertos por regra (`GET /api/firewall/targets/{id}/traffic/rule-hits`).
@immutable
class FirewallRuleHitSummary {
  const FirewallRuleHitSummary({
    required this.ruleId,
    this.packets = 0,
    this.bytes = 0,
    this.lastHitAt,
  });

  final String ruleId;
  final int packets;
  final int bytes;
  final String? lastHitAt;

  bool get isUnused => packets == 0;

  factory FirewallRuleHitSummary.fromJson(Map<String, dynamic> json) {
    return FirewallRuleHitSummary(
      ruleId: (json['ruleId'] ?? '').toString(),
      packets: parseIntOrNull(json['packets'] ?? json['hits']) ?? 0,
      bytes: parseIntOrNull(json['bytes']) ?? 0,
      lastHitAt: json['lastHitAt']?.toString(),
    );
  }
}

/// Destaque efêmero SSE `firewall:threat_detected` para o mapa e a aba Ameaças.
@immutable
class FirewallThreatNotice {
  const FirewallThreatNotice({
    required this.targetId,
    required this.threatKind,
    required this.severity,
    this.sourceIp,
    this.destIp,
    this.destPort,
    this.alertEventId,
    this.title,
    this.occurredAt,
    this.country,
    this.asn,
    this.asnOrg,
  });

  final int targetId;
  final String threatKind;
  final String severity;
  final String? sourceIp;
  final String? destIp;
  final int? destPort;
  final int? alertEventId;
  final String? title;
  final String? occurredAt;
  final String? country;
  final int? asn;
  final String? asnOrg;

  factory FirewallThreatNotice.fromJson(Map<String, dynamic> json) {
    return FirewallThreatNotice(
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      threatKind: (json['threatKind'] ?? 'unknown').toString(),
      severity: (json['severity'] ?? 'warning').toString(),
      sourceIp: json['sourceIp']?.toString(),
      destIp: json['destIp']?.toString(),
      destPort: parseIntOrNull(json['destPort']),
      alertEventId: parseIntOrNull(json['alertEventId']),
      title: json['title']?.toString(),
      occurredAt: (json['detectedAt'] ?? json['occurredAt'])?.toString(),
      country: json['country']?.toString(),
      asn: parseIntOrNull(json['asn']),
      asnOrg: (json['asnOrg'] ?? json['asOrg'])?.toString(),
    );
  }
}

/// Bloqueio rápido (`firewall_quick_blocks`).
@immutable
class FirewallQuickBlock {
  const FirewallQuickBlock({
    required this.id,
    required this.targetId,
    required this.cidr,
    this.family = 'ipv4',
    this.direction = 'ingress',
    this.reason = '',
    this.sourceAlertId,
    this.expiresAt,
    this.status = 'active',
    this.createdAt,
    this.country,
    this.asn,
    this.asnOrg,
  });

  final int id;
  final int targetId;
  final String cidr;
  final String family;

  /// `ingress | egress`
  final String direction;
  final String reason;
  final int? sourceAlertId;
  final String? expiresAt;

  /// `applying | active | revoked | expired | failed`
  final String status;
  final String? createdAt;
  final String? country;
  final int? asn;
  final String? asnOrg;

  bool get isActive => status == 'active' || status == 'applying';

  factory FirewallQuickBlock.fromJson(Map<String, dynamic> json) {
    return FirewallQuickBlock(
      id: parseIntOrNull(json['id']) ?? 0,
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      cidr: (json['cidr'] ?? '').toString(),
      family: (json['family'] ?? 'ipv4').toString(),
      direction: (json['direction'] ?? 'ingress').toString(),
      reason: (json['reason'] ?? '').toString(),
      sourceAlertId: parseIntOrNull(json['sourceAlertId']),
      expiresAt: json['expiresAt']?.toString(),
      status: (json['status'] ?? 'active').toString(),
      createdAt: json['createdAt']?.toString(),
      country: json['country']?.toString(),
      asn: parseIntOrNull(json['asn']),
      asnOrg: (json['asnOrg'] ?? json['asOrg'])?.toString(),
    );
  }
}

/// Serviço exposto conhecido (`firewall_known_services`).
@immutable
class FirewallKnownService {
  const FirewallKnownService({
    required this.id,
    required this.targetId,
    required this.port,
    required this.proto,
    this.status = 'approved',
    this.source = 'manual',
    this.notes,
    this.approved = true,
    this.createdAt,
  });

  final int id;
  final int targetId;
  final int port;
  final String proto;

  /// `approved | ignored`
  final String status;
  final String source;
  final String? notes;
  final bool approved;
  final String? createdAt;

  /// Alias retrocompatível para [notes].
  String? get label => notes;

  factory FirewallKnownService.fromJson(Map<String, dynamic> json) {
    final rawStatus = json['status']?.toString();
    final hasStatus = rawStatus != null && rawStatus.isNotEmpty;
    final approved = hasStatus
        ? rawStatus == 'approved'
        : parseBool(json['approved'], fallback: true);
    return FirewallKnownService(
      id: parseIntOrNull(json['id']) ?? 0,
      targetId: parseIntOrNull(json['targetId']) ?? 0,
      port: parseIntOrNull(json['port']) ?? 0,
      proto: (json['proto'] ?? 'tcp').toString(),
      status: hasStatus ? rawStatus : (approved ? 'approved' : 'ignored'),
      source: (json['source'] ?? 'manual').toString(),
      notes: (json['notes'] ?? json['label'])?.toString(),
      approved: approved,
      createdAt: (json['firstSeenAt'] ?? json['createdAt'])?.toString(),
    );
  }
}

/// Supressão de alertas de ameaça (`firewall_threat_suppressions`).
@immutable
class FirewallThreatSuppression {
  const FirewallThreatSuppression({
    required this.id,
    this.targetId,
    required this.threatKind,
    this.matchType = 'cidr',
    this.matchValue,
    this.reason,
    this.expiresAt,
    this.createdAt,
  });

  final int id;
  final int? targetId;
  final String threatKind;

  /// `ip | cidr | country | asn | service | beacon_tuple | hourly_slot`
  final String matchType;
  final String? matchValue;
  final String? reason;
  final String? expiresAt;
  final String? createdAt;

  /// Alias retrocompatível para [matchValue].
  String? get cidr => matchValue;

  factory FirewallThreatSuppression.fromJson(Map<String, dynamic> json) {
    return FirewallThreatSuppression(
      id: parseIntOrNull(json['id']) ?? 0,
      targetId: parseIntOrNull(json['targetId']),
      threatKind: (json['threatKind'] ?? '').toString(),
      matchType: (json['matchType'] ?? 'cidr').toString(),
      matchValue: (json['matchValue'] ?? json['cidr'])?.toString(),
      reason: json['reason']?.toString(),
      expiresAt: json['expiresAt']?.toString(),
      createdAt: json['createdAt']?.toString(),
    );
  }
}

/// Feed de reputação (`firewall_reputation_feeds`).
@immutable
class FirewallReputationFeed {
  const FirewallReputationFeed({
    required this.id,
    required this.slug,
    required this.name,
    required this.url,
    this.enabled = true,
    this.builtin = true,
    this.entriesCount = 0,
    this.lastSyncedAt,
    this.lastError,
  });

  final int id;
  final String slug;
  final String name;
  final String url;
  final bool enabled;
  final bool builtin;
  final int entriesCount;
  final String? lastSyncedAt;
  final String? lastError;

  factory FirewallReputationFeed.fromJson(Map<String, dynamic> json) {
    return FirewallReputationFeed(
      id: parseIntOrNull(json['id']) ?? 0,
      slug: (json['slug'] ?? '').toString(),
      name: (json['name'] ?? '').toString(),
      url: (json['url'] ?? '').toString(),
      enabled: parseBool(json['enabled'], fallback: true),
      builtin: parseBool(json['builtin'] ?? json['isBuiltin'], fallback: true),
      entriesCount:
          parseIntOrNull(json['entriesCount'] ?? json['entryCount']) ?? 0,
      lastSyncedAt: json['lastSyncedAt']?.toString(),
      lastError: json['lastError']?.toString(),
    );
  }
}

/// Estado do GeoIP DB-IP Lite (ligado por padrão, fail-open, atribuição CC BY 4.0).
@immutable
class FirewallGeoIpStatus {
  const FirewallGeoIpStatus({
    this.enabled = true,
    this.available = false,
    this.provider = 'DB-IP Lite',
    this.attributionText = 'IP Geolocation by DB-IP (CC BY 4.0)',
    this.attributionUrl = 'https://db-ip.com',
    this.lastSyncedAt,
    this.lastError,
  });

  final bool enabled;
  final bool available;
  final String provider;
  final String attributionText;
  final String attributionUrl;
  final String? lastSyncedAt;
  final String? lastError;

  factory FirewallGeoIpStatus.fromJson(Map<String, dynamic> json) {
    return FirewallGeoIpStatus(
      enabled: parseBool(json['enabled'], fallback: true),
      available: parseBool(json['available']),
      provider: (json['provider'] ?? 'DB-IP Lite').toString(),
      attributionText:
          (json['attributionText'] ?? 'IP Geolocation by DB-IP (CC BY 4.0)')
              .toString(),
      attributionUrl: (json['attributionUrl'] ?? 'https://db-ip.com')
          .toString(),
      lastSyncedAt: json['lastSyncedAt']?.toString(),
      lastError: json['lastError']?.toString(),
    );
  }
}
