import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';

const int _maxRecentThreats = 25;
const Duration _trafficQueryTimeout = Duration(seconds: 30);

/// Estado em tempo real (SSE) e sob demanda (HTTP) do tráfego de um alvo.
@immutable
class FirewallTrafficTargetState {
  const FirewallTrafficTargetState({
    this.snapshot,
    this.paused = false,
    this.bufferedFramesCount = 0,
    this.pendingSnapshot,
    this.recentThreats = const <FirewallThreatNotice>[],
    this.history,
    this.topEntries = const <FirewallTrafficTopEntry>[],
    this.topBy = 'talkers',
    this.connectionsPage,
    this.ruleHits = const <FirewallRuleHitSummary>[],
    this.loadingHistory = false,
    this.loadingTop = false,
    this.loadingConnections = false,
    this.loadingRuleHits = false,
    this.error,
  });

  final FirewallTrafficSnapshot? snapshot;
  final bool paused;
  final int bufferedFramesCount;

  /// Último snapshot acumulado enquanto a visualização estava pausada.
  final FirewallTrafficSnapshot? pendingSnapshot;
  final List<FirewallThreatNotice> recentThreats;
  final FirewallTrafficHistoryResponse? history;
  final List<FirewallTrafficTopEntry> topEntries;
  final String topBy;
  final FirewallConnectionsPage? connectionsPage;
  final List<FirewallRuleHitSummary> ruleHits;
  final bool loadingHistory;
  final bool loadingTop;
  final bool loadingConnections;
  final bool loadingRuleHits;
  final String? error;

  FirewallRuleHitSummary? hitForRule(String ruleId) {
    for (final h in ruleHits) {
      if (h.ruleId == ruleId) return h;
    }
    return null;
  }

  FirewallTrafficTargetState copyWith({
    FirewallTrafficSnapshot? snapshot,
    bool? paused,
    int? bufferedFramesCount,
    FirewallTrafficSnapshot? pendingSnapshot,
    bool clearPendingSnapshot = false,
    List<FirewallThreatNotice>? recentThreats,
    FirewallTrafficHistoryResponse? history,
    List<FirewallTrafficTopEntry>? topEntries,
    String? topBy,
    FirewallConnectionsPage? connectionsPage,
    List<FirewallRuleHitSummary>? ruleHits,
    bool? loadingHistory,
    bool? loadingTop,
    bool? loadingConnections,
    bool? loadingRuleHits,
    String? error,
    bool clearError = false,
  }) {
    return FirewallTrafficTargetState(
      snapshot: snapshot ?? this.snapshot,
      paused: paused ?? this.paused,
      bufferedFramesCount: bufferedFramesCount ?? this.bufferedFramesCount,
      pendingSnapshot: clearPendingSnapshot
          ? null
          : (pendingSnapshot ?? this.pendingSnapshot),
      recentThreats: recentThreats ?? this.recentThreats,
      history: history ?? this.history,
      topEntries: topEntries ?? this.topEntries,
      topBy: topBy ?? this.topBy,
      connectionsPage: connectionsPage ?? this.connectionsPage,
      ruleHits: ruleHits ?? this.ruleHits,
      loadingHistory: loadingHistory ?? this.loadingHistory,
      loadingTop: loadingTop ?? this.loadingTop,
      loadingConnections: loadingConnections ?? this.loadingConnections,
      loadingRuleHits: loadingRuleHits ?? this.loadingRuleHits,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

@immutable
class FirewallTrafficState {
  const FirewallTrafficState({
    this.byTarget = const <int, FirewallTrafficTargetState>{},
  });

  final Map<int, FirewallTrafficTargetState> byTarget;

  FirewallTrafficTargetState forTarget(int targetId) =>
      byTarget[targetId] ?? const FirewallTrafficTargetState();

  FirewallTrafficState copyWith({
    Map<int, FirewallTrafficTargetState>? byTarget,
  }) {
    return FirewallTrafficState(byTarget: byTarget ?? this.byTarget);
  }
}

/// Store de tráfego do firewall: 100% alimentada por SSE no modo ao vivo (§9)
/// e por chamadas HTTP pontuais sob demanda para histórico, top talkers e conexões.
class FirewallTrafficNotifier extends Notifier<FirewallTrafficState> {
  // sessão: só cresce.
  int _nextReqId = 0;
  final Map<int, int> _historyReqSeq = <int, int>{};
  final Map<int, int> _topReqSeq = <int, int>{};
  final Map<int, int> _connectionsReqSeq = <int, int>{};
  final Map<int, int> _ruleHitsReqSeq = <int, int>{};

  @override
  FirewallTrafficState build() {
    _historyReqSeq.clear();
    _topReqSeq.clear();
    _connectionsReqSeq.clear();
    _ruleHitsReqSeq.clear();
    return const FirewallTrafficState();
  }

  ApiClient get _api => ref.read(apiClientProvider);

  int _nextSeq(Map<int, int> map, int targetId) {
    final next = ++_nextReqId;
    map[targetId] = next;
    return next;
  }

  void _updateTarget(
    int targetId,
    FirewallTrafficTargetState Function(FirewallTrafficTargetState cur) mutate,
  ) {
    final next = Map<int, FirewallTrafficTargetState>.of(state.byTarget);
    next[targetId] = mutate(state.forTarget(targetId));
    state = state.copyWith(
      byTarget: Map<int, FirewallTrafficTargetState>.unmodifiable(next),
    );
  }

  /// Aplica snapshot SSE `firewall:traffic_snapshot` (sem refetch HTTP — §9).
  void applyTrafficSnapshot(Map<String, dynamic> data) {
    final snapshot = FirewallTrafficSnapshot.fromJson(data);
    if (snapshot.targetId <= 0) return;
    _updateTarget(snapshot.targetId, (cur) {
      if (cur.paused && cur.snapshot != null) {
        return cur.copyWith(
          pendingSnapshot: snapshot,
          bufferedFramesCount: cur.bufferedFramesCount + 1,
        );
      }
      return cur.copyWith(
        snapshot: snapshot,
        clearPendingSnapshot: true,
        bufferedFramesCount: 0,
        clearError: true,
      );
    });
  }

  /// Aplica frame efêmero SSE `firewall:traffic_frame`.
  void applyTrafficFrame(Map<String, dynamic> data) {
    final frame = FirewallTrafficFrame.fromJson(data);
    if (frame.targetId <= 0) return;
    _updateTarget(frame.targetId, (cur) {
      final base =
          cur.pendingSnapshot ??
          cur.snapshot ??
          FirewallTrafficSnapshot(
            targetId: frame.targetId,
            sampleIntervalMs: frame.sampleIntervalMs,
            windowMs: frame.windowMs,
          );
      final updated = base.applyFrame(frame);
      if (cur.paused && cur.snapshot != null) {
        return cur.copyWith(
          pendingSnapshot: updated,
          bufferedFramesCount: cur.bufferedFramesCount + 1,
        );
      }
      return cur.copyWith(
        snapshot: updated,
        clearPendingSnapshot: true,
        bufferedFramesCount: 0,
        clearError: true,
      );
    });
  }

  /// Destaque efêmero SSE `firewall:threat_detected` para anel de alerta no mapa.
  void applyThreatDetected(Map<String, dynamic> data) {
    final threat = FirewallThreatNotice.fromJson(data);
    if (threat.targetId <= 0) return;
    _updateTarget(threat.targetId, (cur) {
      final merged = <FirewallThreatNotice>[threat, ...cur.recentThreats];
      final trimmed = merged.length > _maxRecentThreats
          ? merged.sublist(0, _maxRecentThreats)
          : merged;
      return cur.copyWith(
        recentThreats: List<FirewallThreatNotice>.unmodifiable(trimmed),
      );
    });
  }

  void togglePause(int targetId) {
    final cur = state.forTarget(targetId);
    setPaused(targetId, !cur.paused);
  }

  void setPaused(int targetId, bool paused) {
    _updateTarget(targetId, (cur) {
      if (!paused && cur.pendingSnapshot != null) {
        return cur.copyWith(
          paused: false,
          snapshot: cur.pendingSnapshot,
          clearPendingSnapshot: true,
          bufferedFramesCount: 0,
        );
      }
      return cur.copyWith(
        paused: paused,
        bufferedFramesCount: paused ? cur.bufferedFramesCount : 0,
      );
    });
  }

  /// Série histórica sob demanda (`GET /api/firewall/targets/{id}/traffic/history`).
  Future<void> fetchHistory(
    int targetId, {
    required String from,
    required String to,
    required String granularity,
  }) async {
    final reqId = _nextSeq(_historyReqSeq, targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(loadingHistory: true, clearError: true),
    );
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/traffic/history',
        queryParameters: <String, dynamic>{
          'from': from,
          'to': to,
          'granularity': granularity,
        },
        timeout: _trafficQueryTimeout,
      );
      if (_historyReqSeq[targetId] != reqId) return;
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      final parsed = FirewallTrafficHistoryResponse.fromJson(<String, dynamic>{
        'targetId': targetId,
        'granularity': granularity,
        ...obj,
      });
      _updateTarget(
        targetId,
        (s) => s.copyWith(history: parsed, loadingHistory: false),
      );
    } catch (err) {
      if (_historyReqSeq[targetId] != reqId) return;
      _updateTarget(
        targetId,
        (s) => s.copyWith(loadingHistory: false, error: describeError(err)),
      );
    }
  }

  /// Top talkers / portas / bloqueados / regras (`GET .../traffic/top`).
  Future<void> fetchTop(int targetId, {String by = 'talkers'}) async {
    final reqId = _nextSeq(_topReqSeq, targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(loadingTop: true, topBy: by, clearError: true),
    );
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/traffic/top',
        queryParameters: <String, dynamic>{'by': by},
        timeout: _trafficQueryTimeout,
      );
      if (_topReqSeq[targetId] != reqId) return;
      final map = asJsonMap(raw);
      final entries = asJsonList(
        raw is List ? raw : (map['items'] ?? map['entries'] ?? map['data']),
        FirewallTrafficTopEntry.fromJson,
      );
      _updateTarget(
        targetId,
        (s) => s.copyWith(topEntries: entries, loadingTop: false, topBy: by),
      );
    } catch (err) {
      if (_topReqSeq[targetId] != reqId) return;
      _updateTarget(
        targetId,
        (s) => s.copyWith(loadingTop: false, error: describeError(err)),
      );
    }
  }

  /// Conexões completas paginadas sob demanda (`GET .../traffic/connections`).
  Future<void> fetchConnections(
    int targetId, {
    int page = 1,
    int limit = 50,
    String? zone,
    String? verdict,
    String? ip,
    int? port,
  }) async {
    final reqId = _nextSeq(_connectionsReqSeq, targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(loadingConnections: true, clearError: true),
    );
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/traffic/connections',
        queryParameters: <String, dynamic>{
          'page': page,
          'limit': limit,
          if (zone != null && zone.isNotEmpty) 'zone': zone,
          if (verdict != null && verdict.isNotEmpty) 'verdict': verdict,
          if (ip != null && ip.isNotEmpty) 'ip': ip,
          'port': ?port,
        },
        timeout: _trafficQueryTimeout,
      );
      if (_connectionsReqSeq[targetId] != reqId) return;
      final parsed = FirewallConnectionsPage.fromJson(asJsonMap(raw));
      _updateTarget(
        targetId,
        (s) => s.copyWith(connectionsPage: parsed, loadingConnections: false),
      );
    } catch (err) {
      if (_connectionsReqSeq[targetId] != reqId) return;
      _updateTarget(
        targetId,
        (s) => s.copyWith(loadingConnections: false, error: describeError(err)),
      );
    }
  }

  /// Acertos agregados por regra (`GET .../traffic/rule-hits?days=14`).
  Future<void> fetchRuleHits(int targetId, {int days = 14}) async {
    final reqId = _nextSeq(_ruleHitsReqSeq, targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(loadingRuleHits: true, clearError: true),
    );
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/traffic/rule-hits',
        queryParameters: <String, dynamic>{'days': days},
        timeout: _trafficQueryTimeout,
      );
      if (_ruleHitsReqSeq[targetId] != reqId) return;
      final map = asJsonMap(raw);
      final hits = asJsonList(
        raw is List ? raw : (map['data'] ?? map['items'] ?? map['ruleHits']),
        FirewallRuleHitSummary.fromJson,
      );
      _updateTarget(
        targetId,
        (s) => s.copyWith(ruleHits: hits, loadingRuleHits: false),
      );
    } catch (err) {
      if (_ruleHitsReqSeq[targetId] != reqId) return;
      _updateTarget(
        targetId,
        (s) => s.copyWith(loadingRuleHits: false, error: describeError(err)),
      );
    }
  }
}

final firewallTrafficProvider =
    NotifierProvider<FirewallTrafficNotifier, FirewallTrafficState>(
      FirewallTrafficNotifier.new,
    );
