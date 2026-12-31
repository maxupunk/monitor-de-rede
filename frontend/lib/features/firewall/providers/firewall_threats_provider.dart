import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_targets_provider.dart';

const Duration _threatsTimeout = Duration(seconds: 30);

/// Resultado de bloqueio rápido (incluindo detecção explícita de trava anti-lockout HTTP 422).
@immutable
class QuickBlockActionResult {
  const QuickBlockActionResult({
    required this.ok,
    this.createdBlock,
    this.blockedTargets = 0,
    this.skippedTargets = 0,
    this.isAntiLockoutRejected = false,
    this.errorMessage,
  });

  final bool ok;
  final FirewallQuickBlock? createdBlock;
  final int blockedTargets;
  final int skippedTargets;
  final bool isAntiLockoutRejected;
  final String? errorMessage;
}

@immutable
class FirewallThreatsState {
  const FirewallThreatsState({
    this.quickBlocksByTarget = const <int, List<FirewallQuickBlock>>{},
    this.knownServicesByTarget = const <int, List<FirewallKnownService>>{},
    this.suppressions = const <FirewallThreatSuppression>[],
    this.reputationFeeds = const <FirewallReputationFeed>[],
    this.geoipStatus = const FirewallGeoIpStatus(),
    this.loading = false,
    this.actionLoading = false,
    this.syncingFeedId,
    this.syncingGeoip = false,
    this.error,
  });

  final Map<int, List<FirewallQuickBlock>> quickBlocksByTarget;
  final Map<int, List<FirewallKnownService>> knownServicesByTarget;
  final List<FirewallThreatSuppression> suppressions;
  final List<FirewallReputationFeed> reputationFeeds;
  final FirewallGeoIpStatus geoipStatus;
  final bool loading;
  final bool actionLoading;
  final int? syncingFeedId;
  final bool syncingGeoip;
  final String? error;

  List<FirewallQuickBlock> quickBlocksFor(int targetId) =>
      quickBlocksByTarget[targetId] ?? const <FirewallQuickBlock>[];

  List<FirewallKnownService> knownServicesFor(int targetId) =>
      knownServicesByTarget[targetId] ?? const <FirewallKnownService>[];

  FirewallThreatsState copyWith({
    Map<int, List<FirewallQuickBlock>>? quickBlocksByTarget,
    Map<int, List<FirewallKnownService>>? knownServicesByTarget,
    List<FirewallThreatSuppression>? suppressions,
    List<FirewallReputationFeed>? reputationFeeds,
    FirewallGeoIpStatus? geoipStatus,
    bool? loading,
    bool? actionLoading,
    int? syncingFeedId,
    bool clearSyncingFeed = false,
    bool? syncingGeoip,
    String? error,
    bool clearError = false,
  }) {
    return FirewallThreatsState(
      quickBlocksByTarget: quickBlocksByTarget ?? this.quickBlocksByTarget,
      knownServicesByTarget:
          knownServicesByTarget ?? this.knownServicesByTarget,
      suppressions: suppressions ?? this.suppressions,
      reputationFeeds: reputationFeeds ?? this.reputationFeeds,
      geoipStatus: geoipStatus ?? this.geoipStatus,
      loading: loading ?? this.loading,
      actionLoading: actionLoading ?? this.actionLoading,
      syncingFeedId: clearSyncingFeed
          ? null
          : (syncingFeedId ?? this.syncingFeedId),
      syncingGeoip: syncingGeoip ?? this.syncingGeoip,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class FirewallThreatsNotifier extends Notifier<FirewallThreatsState> {
  @override
  FirewallThreatsState build() => const FirewallThreatsState();

  ApiClient get _api => ref.read(apiClientProvider);

  Future<void> fetchQuickBlocks(int targetId) async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/quick-blocks',
        timeout: _threatsTimeout,
      );
      final map = asJsonMap(raw);
      final blocks = asJsonList(
        raw is List ? raw : (map['data'] ?? map['quickBlocks'] ?? map['items']),
        FirewallQuickBlock.fromJson,
      );
      final next = Map<int, List<FirewallQuickBlock>>.of(
        state.quickBlocksByTarget,
      )..[targetId] = blocks;
      state = state.copyWith(
        quickBlocksByTarget: Map<int, List<FirewallQuickBlock>>.unmodifiable(
          next,
        ),
        loading: false,
      );
    } catch (err) {
      state = state.copyWith(loading: false, error: describeError(err));
    }
  }

  /// Bloqueio 1 clique (`POST /api/firewall/targets/{id}/quick-blocks`) — só `admin`.
  /// Trata explicitamente `HTTP 422` (trava anti-lockout).
  Future<QuickBlockActionResult> createQuickBlock({
    required int targetId,
    required String cidr,
    String direction = 'ingress',
    int? ttlSecs,
    String reason = '',
    int? sourceAlertId,
    List<int>? fleetTargetIds,
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    final ids = (fleetTargetIds != null && fleetTargetIds.isNotEmpty)
        ? fleetTargetIds
        : <int>[targetId];
    FirewallQuickBlock? firstCreated;
    var okCount = 0;
    var skipped = 0;
    String? lastErr;
    var antiLockout = false;

    for (final id in ids) {
      try {
        final raw = await _api.post<dynamic>(
          '/firewall/targets/$id/quick-blocks',
          data: <String, dynamic>{
            'cidr': cidr.trim(),
            'direction': direction,
            'ttlSecs': ?ttlSecs,
            if (reason.trim().isNotEmpty) 'reason': reason.trim(),
            'sourceAlertId': ?sourceAlertId,
          },
          timeout: _threatsTimeout,
        );
        final map = asJsonMap(raw);
        final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
        final created = FirewallQuickBlock.fromJson(obj);
        firstCreated ??= created;
        okCount++;
        final next = Map<int, List<FirewallQuickBlock>>.of(
          state.quickBlocksByTarget,
        );
        final cur = next[id] ?? const <FirewallQuickBlock>[];
        next[id] = <FirewallQuickBlock>[
          created,
          ...cur.where((b) => b.id != created.id),
        ];
        state = state.copyWith(
          quickBlocksByTarget: Map<int, List<FirewallQuickBlock>>.unmodifiable(
            next,
          ),
        );
      } on ApiException catch (apiErr) {
        if (apiErr.statusCode == 422) {
          antiLockout = true;
          lastErr = apiErr.message;
        } else {
          lastErr = describeError(apiErr);
        }
        skipped++;
      } catch (err) {
        lastErr = describeError(err);
        skipped++;
      }
    }

    state = state.copyWith(
      actionLoading: false,
      error: okCount == 0 ? lastErr : null,
    );
    if (okCount > 0) {
      await ref.read(firewallTargetsProvider.notifier).refreshIfLoaded();
    }
    return QuickBlockActionResult(
      ok: okCount > 0,
      createdBlock: firstCreated,
      blockedTargets: okCount,
      skippedTargets: skipped,
      isAntiLockoutRejected: antiLockout && okCount == 0,
      errorMessage: okCount == 0 ? lastErr : null,
    );
  }

  Future<bool> revokeQuickBlock(int targetId, int blockId) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      await _api.delete<dynamic>(
        '/firewall/targets/$targetId/quick-blocks/$blockId',
        timeout: _threatsTimeout,
      );
      final next = Map<int, List<FirewallQuickBlock>>.of(
        state.quickBlocksByTarget,
      );
      final cur = next[targetId] ?? const <FirewallQuickBlock>[];
      next[targetId] = cur
          .where((b) => b.id != blockId)
          .toList(growable: false);
      state = state.copyWith(
        quickBlocksByTarget: Map<int, List<FirewallQuickBlock>>.unmodifiable(
          next,
        ),
        actionLoading: false,
      );
      await ref.read(firewallTargetsProvider.notifier).refreshIfLoaded();
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  Future<void> fetchKnownServices(int targetId) async {
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/known-services',
        timeout: _threatsTimeout,
      );
      final map = asJsonMap(raw);
      final services = asJsonList(
        raw is List ? raw : (map['data'] ?? map['items'] ?? map['services']),
        FirewallKnownService.fromJson,
      );
      final next = Map<int, List<FirewallKnownService>>.of(
        state.knownServicesByTarget,
      )..[targetId] = services;
      state = state.copyWith(
        knownServicesByTarget:
            Map<int, List<FirewallKnownService>>.unmodifiable(next),
      );
    } catch (err) {
      state = state.copyWith(error: describeError(err));
    }
  }

  Future<bool> approveKnownService({
    required int targetId,
    required int port,
    required String proto,
    String? notes,
    String status = 'approved',
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      await _api.post<dynamic>(
        '/firewall/targets/$targetId/known-services/approve',
        data: <String, dynamic>{
          'port': port,
          'proto': proto,
          'status': status,
          if (notes != null && notes.trim().isNotEmpty) 'notes': notes.trim(),
        },
        timeout: _threatsTimeout,
      );
      state = state.copyWith(actionLoading: false);
      await fetchKnownServices(targetId);
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  Future<void> fetchSuppressions({int? targetId}) async {
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/suppressions',
        queryParameters: <String, dynamic>{'targetId': ?targetId},
        timeout: _threatsTimeout,
      );
      final map = asJsonMap(raw);
      final items = asJsonList(
        raw is List
            ? raw
            : (map['data'] ?? map['items'] ?? map['suppressions']),
        FirewallThreatSuppression.fromJson,
      );
      state = state.copyWith(suppressions: items);
    } catch (err) {
      state = state.copyWith(error: describeError(err));
    }
  }

  /// Monta o payload de `CreateSuppressionInput` esperado pelo backend Rust.
  static Map<String, dynamic> buildCreateSuppressionPayload({
    int? targetId,
    String? threatKind,
    String? matchType,
    required String matchValue,
    String? reason,
    DateTime? expiresAt,
    int? ttlHours,
    DateTime? now,
  }) {
    final trimmedValue = matchValue.trim();
    final effectiveMatchType =
        (matchType != null && matchType.trim().isNotEmpty)
        ? matchType.trim()
        : (trimmedValue.contains('/') ? 'cidr' : 'ip');
    final effectiveExpiresAt =
        expiresAt?.toUtc() ??
        (ttlHours != null && ttlHours > 0
            ? (now ?? DateTime.now()).toUtc().add(Duration(hours: ttlHours))
            : null);
    return <String, dynamic>{
      'targetId': ?targetId,
      if (threatKind != null && threatKind.trim().isNotEmpty)
        'threatKind': threatKind.trim(),
      'matchType': effectiveMatchType,
      'matchValue': trimmedValue,
      if (reason != null && reason.trim().isNotEmpty) 'reason': reason.trim(),
      if (effectiveExpiresAt != null)
        'expiresAt': effectiveExpiresAt.toIso8601String(),
    };
  }

  Future<bool> createSuppression({
    int? targetId,
    String? threatKind,
    String? matchType,
    required String matchValue,
    String? reason,
    DateTime? expiresAt,
    int? ttlHours,
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      await _api.post<dynamic>(
        '/firewall/suppressions',
        data: buildCreateSuppressionPayload(
          targetId: targetId,
          threatKind: threatKind,
          matchType: matchType,
          matchValue: matchValue,
          reason: reason,
          expiresAt: expiresAt,
          ttlHours: ttlHours,
        ),
        timeout: _threatsTimeout,
      );
      state = state.copyWith(actionLoading: false);
      await fetchSuppressions(targetId: targetId);
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  Future<bool> deleteSuppression(int suppressionId) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      await _api.delete<dynamic>(
        '/firewall/suppressions/$suppressionId',
        timeout: _threatsTimeout,
      );
      state = state.copyWith(
        suppressions: state.suppressions
            .where((s) => s.id != suppressionId)
            .toList(growable: false),
        actionLoading: false,
      );
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  Future<void> fetchReputationFeeds() async {
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/reputation-feeds',
        timeout: _threatsTimeout,
      );
      final map = asJsonMap(raw);
      final feeds = asJsonList(
        raw is List ? raw : (map['data'] ?? map['feeds'] ?? map['items']),
        FirewallReputationFeed.fromJson,
      );
      final rawGeoip = map['geoip'];
      state = state.copyWith(
        reputationFeeds: feeds,
        geoipStatus: rawGeoip is Map
            ? FirewallGeoIpStatus.fromJson(asJsonMap(rawGeoip))
            : state.geoipStatus,
      );
    } catch (err) {
      state = state.copyWith(error: describeError(err));
    }
  }

  Future<bool> toggleReputationFeed(int feedId, bool enabled) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      await _api.put<dynamic>(
        '/firewall/reputation-feeds/$feedId',
        data: <String, dynamic>{'enabled': enabled},
        timeout: _threatsTimeout,
      );
      state = state.copyWith(actionLoading: false);
      await fetchReputationFeeds();
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  Future<bool> syncReputationFeed(int feedId) async {
    state = state.copyWith(syncingFeedId: feedId, clearError: true);
    try {
      await _api.post<dynamic>(
        '/firewall/reputation-feeds/$feedId/sync',
        timeout: const Duration(seconds: 60),
      );
      state = state.copyWith(clearSyncingFeed: true);
      await fetchReputationFeeds();
      return true;
    } catch (err) {
      state = state.copyWith(clearSyncingFeed: true, error: describeError(err));
      return false;
    }
  }

  Future<void> fetchGeoIpStatus() async {
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/geoip',
        timeout: _threatsTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      state = state.copyWith(geoipStatus: FirewallGeoIpStatus.fromJson(obj));
    } catch (_) {
      // Fail-open: mantém estado padrão DB-IP Lite quando rota ainda não responde.
    }
  }

  Future<bool> setGeoIpEnabled(bool enabled) async {
    state = state.copyWith(syncingGeoip: true, clearError: true);
    try {
      final raw = await _api.put<dynamic>(
        '/firewall/geoip',
        data: <String, dynamic>{'enabled': enabled},
        timeout: _threatsTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      state = state.copyWith(
        geoipStatus: FirewallGeoIpStatus.fromJson(<String, dynamic>{
          ...obj,
          'enabled': enabled,
        }),
        syncingGeoip: false,
      );
      return true;
    } catch (err) {
      state = state.copyWith(syncingGeoip: false, error: describeError(err));
      return false;
    }
  }

  Future<bool> syncGeoIpNow() async {
    state = state.copyWith(syncingGeoip: true, clearError: true);
    try {
      await _api.post<dynamic>(
        '/firewall/geoip/sync',
        timeout: const Duration(seconds: 60),
      );
      state = state.copyWith(syncingGeoip: false);
      await fetchGeoIpStatus();
      return true;
    } catch (err) {
      state = state.copyWith(syncingGeoip: false, error: describeError(err));
      return false;
    }
  }
}

final firewallThreatsProvider =
    NotifierProvider<FirewallThreatsNotifier, FirewallThreatsState>(
      FirewallThreatsNotifier.new,
    );
