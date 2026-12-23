import 'dart:ui' show Offset;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/models/topology_models.dart';
import 'package:netmonitor_app/features/network/topology/engine/topology_layouts.dart';

@immutable
class TopologyState {
  const TopologyState({
    this.nodes = const <TopologyNodeModel>[],
    this.edges = const <TopologyEdgeModel>[],
    this.positions = const <int, TopologyPosition>{},
    this.pluginActions = const <int, List<TopologyPluginActionModel>>{},
    this.siteId,
    this.layoutMode = TopologyLayoutMode.hierarchical,
    this.viewPrefs = const TopologyViewPrefs(),
    this.highlightedPath,
    this.loading = false,
    this.loaded = false,
    this.recalculating = false,
    this.savingLayout = false,
    this.remoteLayoutRevision = 0,
    this.error,
    this.layoutError,
    this.actionError,
  });

  final List<TopologyNodeModel> nodes;
  final List<TopologyEdgeModel> edges;
  final Map<int, TopologyPosition> positions;
  final Map<int, List<TopologyPluginActionModel>> pluginActions;
  final int? siteId;
  final TopologyLayoutMode layoutMode;
  final TopologyViewPrefs viewPrefs;
  final TopologyPathModel? highlightedPath;
  final bool loading;
  final bool loaded;
  final bool recalculating;
  final bool savingLayout;
  final int remoteLayoutRevision;
  final String? error;

  /// As posições salvas não puderam ser lidas: o que está na tela pode não ser
  /// o que foi guardado.
  final String? layoutError;
  final String? actionError;

  TopologyState copyWith({
    List<TopologyNodeModel>? nodes,
    List<TopologyEdgeModel>? edges,
    Map<int, TopologyPosition>? positions,
    Map<int, List<TopologyPluginActionModel>>? pluginActions,
    int? siteId,
    bool clearSiteId = false,
    TopologyLayoutMode? layoutMode,
    TopologyViewPrefs? viewPrefs,
    TopologyPathModel? highlightedPath,
    bool clearHighlightedPath = false,
    bool? loading,
    bool? loaded,
    bool? recalculating,
    bool? savingLayout,
    int? remoteLayoutRevision,
    String? error,
    bool clearError = false,
    String? layoutError,
    bool clearLayoutError = false,
    String? actionError,
    bool clearActionError = false,
  }) {
    return TopologyState(
      nodes: nodes ?? this.nodes,
      edges: edges ?? this.edges,
      positions: positions ?? this.positions,
      pluginActions: pluginActions ?? this.pluginActions,
      siteId: clearSiteId ? null : (siteId ?? this.siteId),
      layoutMode: layoutMode ?? this.layoutMode,
      viewPrefs: viewPrefs ?? this.viewPrefs,
      highlightedPath: clearHighlightedPath
          ? null
          : (highlightedPath ?? this.highlightedPath),
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      recalculating: recalculating ?? this.recalculating,
      savingLayout: savingLayout ?? this.savingLayout,
      remoteLayoutRevision: remoteLayoutRevision ?? this.remoteLayoutRevision,
      error: clearError ? null : (error ?? this.error),
      layoutError: clearLayoutError ? null : (layoutError ?? this.layoutError),
      actionError: clearActionError ? null : (actionError ?? this.actionError),
    );
  }
}

/// O que o operador moveu num site e ainda não salvou. Fica guardado quando ele
/// sai do mapa ou troca de site, para continuar de onde parou.
@immutable
class TopologyLayoutDraft {
  const TopologyLayoutDraft({
    required this.positions,
    required this.base,
    required this.movedNodeIds,
    required this.layoutReplaced,
  });

  final Map<int, Offset> positions;

  /// As posições de antes de mover: é para elas que "Descartar" volta.
  final Map<int, Offset> base;
  final Set<int> movedNodeIds;
  final bool layoutReplaced;
}

class TopologyNotifier extends Notifier<TopologyState> {
  final Map<int?, TopologyLayoutDraft> _drafts = <int?, TopologyLayoutDraft>{};

  void keepLayoutDraft(int? siteId, TopologyLayoutDraft draft) =>
      _drafts[siteId] = draft;

  /// Devolve o rascunho do site, uma vez.
  TopologyLayoutDraft? takeLayoutDraft(int? siteId) => _drafts.remove(siteId);

  void dropLayoutDrafts() => _drafts.clear();

  final Map<int, TopologyPosition> _unsavedPositions =
      <int, TopologyPosition>{};
  final LatestRequest _graphRequest = LatestRequest();
  final LatestRequest _pathRequest = LatestRequest();

  /// Até quando o próximo `topology:layout_updated` é o eco do salvamento que
  /// esta tela acabou de fazer, e não a mudança de outra pessoa.
  DateTime? _ownLayoutEchoUntil;

  static const Duration _ownLayoutEchoWindow = Duration(seconds: 10);

  @override
  TopologyState build() {
    // Rascunho e posições não salvas são de quem os fez.
    _drafts.clear();
    _unsavedPositions.clear();
    _ownLayoutEchoUntil = null;
    return const TopologyState();
  }

  Future<void> fetchTopology({
    int? siteId,
    bool updateSiteFilter = false,
    bool showLoading = true,
    bool preserveUnsavedPositions = false,
  }) async {
    final targetSite = updateSiteFilter ? siteId : state.siteId;
    final siteChanged = updateSiteFilter && targetSite != state.siteId;
    if (!preserveUnsavedPositions || siteChanged) {
      _unsavedPositions.clear();
    }
    final ticket = _graphRequest.begin();
    final knownPositions = siteChanged || !state.loaded
        ? const <int, TopologyPosition>{}
        : state.positions;
    state = state.copyWith(
      siteId: targetSite,
      clearSiteId: updateSiteFilter && siteId == null,
      loading: showLoading ? true : state.loading,
      clearError: true,
    );

    try {
      final api = ref.read(apiClientProvider);
      final query = targetSite != null
          ? <String, dynamic>{'siteId': targetSite}
          : null;
      String? layoutError;
      final results = await Future.wait<Object?>(<Future<Object?>>[
        api.get<dynamic>('/topology', queryParameters: query),
        api.get<dynamic>('/topology/layout', queryParameters: query).catchError(
          (Object err) {
            layoutError = describeError(err);
            return null;
          },
        ),
      ]);
      if (!_graphRequest.isCurrent(ticket)) return;

      final graphMap = asJsonMap(results[0]);
      final parsedNodes = asJsonMapList(
        graphMap['nodes'],
      ).map(TopologyNodeModel.fromJson).toList(growable: false);
      final parsedEdges = asJsonMapList(
        graphMap['edges'],
      ).map(TopologyEdgeModel.fromJson).toList(growable: false);

      // Sem o layout salvo, a tela fica como estava em vez de embaralhar.
      final savedPositions = <int, TopologyPosition>{
        if (layoutError != null) ...knownPositions,
      };
      if (results[1] is Map) {
        for (final item in asJsonMapList(asJsonMap(results[1])['nodes'])) {
          final id = parseIntOrNull(item['deviceId'] ?? item['id']);
          final x = parseDoubleOrNull(item['x']);
          final y = parseDoubleOrNull(item['y']);
          if (id != null && x != null && y != null) {
            savedPositions[id] = TopologyPosition(x, y);
          }
        }
      }

      final computed = computeTopologyLayout(
        parsedNodes,
        parsedEdges,
        state.layoutMode,
        existing: savedPositions,
      );

      if (preserveUnsavedPositions && _unsavedPositions.isNotEmpty) {
        final nodeIds = parsedNodes.map((n) => n.id).toSet();
        for (final entry in _unsavedPositions.entries) {
          if (nodeIds.contains(entry.key)) {
            computed[entry.key] = entry.value;
          }
        }
      }

      state = state.copyWith(
        nodes: parsedNodes,
        edges: parsedEdges,
        positions: computed,
        loading: false,
        loaded: true,
        layoutError: layoutError,
        clearLayoutError: layoutError == null,
      );

      // Carrega ações de plugin para nós visíveis em background.
      if (parsedNodes.isNotEmpty) {
        _fetchPluginActions(
          ticket,
          parsedNodes.map((n) => n.id).toList(growable: false),
        );
      }
    } catch (err) {
      if (!_graphRequest.isCurrent(ticket)) return;
      state = state.copyWith(loading: false, error: describeError(err));
    }
  }

  Future<void> _fetchPluginActions(int ticket, List<int> deviceIds) async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>(
            '/plugins/topology-actions',
            queryParameters: <String, dynamic>{
              'deviceIds': deviceIds.join(','),
            },
          );
      final map = asJsonMap(raw);
      final out = <int, List<TopologyPluginActionModel>>{};
      map.forEach((key, value) {
        final id = int.tryParse(key);
        if (id != null) {
          out[id] = asJsonMapList(
            value,
          ).map(TopologyPluginActionModel.fromJson).toList(growable: false);
        }
      });
      if (!_graphRequest.isCurrent(ticket)) return;
      state = state.copyWith(pluginActions: out);
    } catch (_) {}
  }

  void refreshIfLoaded() {
    if (!state.loaded) return;
    fetchTopology(showLoading: false, preserveUnsavedPositions: true);
  }

  void setViewPrefs(TopologyViewPrefs prefs) {
    state = state.copyWith(viewPrefs: prefs);
  }

  void applyLayoutMode(TopologyLayoutMode mode) {
    final computed = computeTopologyLayout(state.nodes, state.edges, mode);
    _unsavedPositions.clear();
    state = state.copyWith(layoutMode: mode, positions: computed);
  }

  void moveNode(
    int nodeId,
    TopologyPosition nextPosition, {
    bool markUnsaved = true,
  }) {
    if (markUnsaved) {
      _unsavedPositions[nodeId] = nextPosition;
    } else {
      _unsavedPositions.remove(nodeId);
    }
    state = state.copyWith(
      positions: <int, TopologyPosition>{
        ...state.positions,
        nodeId: nextPosition,
      },
    );
  }

  void clearUnsavedPositions({Iterable<int>? nodeIds}) {
    if (nodeIds == null) {
      _unsavedPositions.clear();
      return;
    }
    for (final id in nodeIds) {
      _unsavedPositions.remove(id);
    }
  }

  Future<bool> saveLayout({
    List<int>? onlyNodeIds,
    Map<int, TopologyPosition>? overridePositions,
  }) async {
    final mergedPositions =
        overridePositions != null && overridePositions.isNotEmpty
        ? <int, TopologyPosition>{...state.positions, ...overridePositions}
        : state.positions;
    final targets = onlyNodeIds ?? mergedPositions.keys.toList(growable: false);
    final sentUnsaved = Map<int, TopologyPosition>.of(_unsavedPositions);
    final changes = <Map<String, dynamic>>[];
    for (final id in targets) {
      final pos = mergedPositions[id];
      if (pos != null) {
        changes.add(<String, dynamic>{'deviceId': id, 'x': pos.x, 'y': pos.y});
      }
    }
    if (changes.isEmpty) return true;
    // Gravar tudo sem ter lido o layout salvo trocaria o desenho guardado pelo
    // que o motor calculou.
    if (onlyNodeIds == null && state.layoutError != null) {
      state = state.copyWith(
        actionError:
            'As posições salvas não puderam ser lidas. Atualize o mapa antes '
            'de salvar o layout inteiro.',
      );
      return false;
    }
    state = state.copyWith(
      positions: mergedPositions,
      savingLayout: true,
      clearActionError: true,
    );
    final api = ref.read(apiClientProvider);
    void forgetSaved(Iterable<int> ids) => _unsavedPositions.removeWhere(
      (id, pos) => ids.contains(id) && identical(pos, sentUnsaved[id]),
    );
    _ownLayoutEchoUntil = DateTime.now().add(_ownLayoutEchoWindow);
    try {
      await api.patch<dynamic>(
        '/topology/layout',
        queryParameters: state.siteId != null
            ? <String, dynamic>{'siteId': state.siteId}
            : null,
        data: <String, dynamic>{'nodes': changes},
      );
      forgetSaved(targets);
      state = state.copyWith(savingLayout: false);
      return true;
    } catch (err) {
      final unsupported =
          err is ApiException &&
          (err.statusCode == 404 || err.statusCode == 405);
      if (unsupported && state.layoutError == null) {
        return _replaceLayout(api, mergedPositions, forgetSaved);
      }
      _ownLayoutEchoUntil = null;
      state = state.copyWith(
        savingLayout: false,
        actionError: describeError(err),
      );
      return false;
    }
  }

  /// Central sem o salvamento parcial: grava o layout inteiro.
  Future<bool> _replaceLayout(
    ApiClient api,
    Map<int, TopologyPosition> positions,
    void Function(Iterable<int> ids) forgetSaved,
  ) async {
    try {
      await api.put<dynamic>(
        '/topology/layout',
        queryParameters: state.siteId != null
            ? <String, dynamic>{'siteId': state.siteId}
            : null,
        data: <String, dynamic>{
          'nodes': <Map<String, dynamic>>[
            for (final e in positions.entries)
              <String, dynamic>{
                'deviceId': e.key,
                'x': e.value.x,
                'y': e.value.y,
              },
          ],
        },
      );
      forgetSaved(positions.keys);
      state = state.copyWith(savingLayout: false);
      return true;
    } catch (err) {
      _ownLayoutEchoUntil = null;
      state = state.copyWith(
        savingLayout: false,
        actionError: describeError(err),
      );
      return false;
    }
  }

  Future<bool> addLink(Map<String, dynamic> payload) async {
    state = state.copyWith(clearActionError: true);
    try {
      await ref
          .read(apiClientProvider)
          .post<dynamic>('/topology/links', data: payload);
      await fetchTopology(showLoading: false);
      return true;
    } catch (err) {
      state = state.copyWith(actionError: describeError(err));
      return false;
    }
  }

  Future<bool> updateLink(int linkId, Map<String, dynamic> payload) async {
    state = state.copyWith(clearActionError: true);
    try {
      await ref
          .read(apiClientProvider)
          .put<dynamic>('/topology/links/$linkId', data: payload);
      await fetchTopology(showLoading: false);
      return true;
    } catch (err) {
      state = state.copyWith(actionError: describeError(err));
      return false;
    }
  }

  Future<bool> deleteLink(int linkId) async {
    state = state.copyWith(clearActionError: true);
    try {
      await ref
          .read(apiClientProvider)
          .delete<dynamic>('/topology/links/$linkId');
      state = state.copyWith(
        edges: state.edges.where((e) => e.id != linkId).toList(growable: false),
      );
      await fetchTopology(showLoading: false);
      return true;
    } catch (err) {
      state = state.copyWith(actionError: describeError(err));
      return false;
    }
  }

  Future<bool> createUnmanagedSwitch(Map<String, dynamic> payload) async {
    state = state.copyWith(clearActionError: true);
    try {
      await ref
          .read(apiClientProvider)
          .post<dynamic>('/topology/unmanaged-switch', data: payload);
      await fetchTopology(showLoading: false);
      return true;
    } catch (err) {
      state = state.copyWith(actionError: describeError(err));
      return false;
    }
  }

  Future<bool> recalculateTopology() async {
    state = state.copyWith(recalculating: true, clearActionError: true);
    try {
      await ref.read(apiClientProvider).post<dynamic>('/topology/recalculate');
      await fetchTopology(showLoading: false);
      state = state.copyWith(recalculating: false);
      return true;
    } catch (err) {
      state = state.copyWith(
        recalculating: false,
        actionError: describeError(err),
      );
      return false;
    }
  }

  Future<TopologyPathModel?> fetchPath(int fromId, int toId) async {
    final ticket = _pathRequest.begin();
    state = state.copyWith(clearActionError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>(
            '/topology/path',
            queryParameters: <String, dynamic>{'from': fromId, 'to': toId},
          );
      final parsed = TopologyPathModel.fromJson(asJsonMap(raw));
      if (!_pathRequest.isCurrent(ticket)) return null;
      state = state.copyWith(highlightedPath: parsed);
      return parsed;
    } catch (err) {
      state = state.copyWith(actionError: describeError(err));
      return null;
    }
  }

  void clearHighlightedPath() {
    _pathRequest.invalidate();
    state = state.copyWith(clearHighlightedPath: true);
  }

  // ── SSE Realtime Handlers ─────────────────────────────────────────────────

  /// Recalcula a situação dos enlaces que [changed] aponta, com o estado atual
  /// dos equipamentos das duas pontas.
  List<TopologyEdgeModel> _settleEdges(
    List<TopologyEdgeModel> edges,
    List<TopologyNodeModel> nodes,
    bool Function(int index, TopologyEdgeModel edge) changed, {
    bool clearTrafficOnDown = false,
  }) {
    final statusById = <int, String>{for (final n in nodes) n.id: n.status};
    return <TopologyEdgeModel>[
      for (final (i, edge) in edges.indexed)
        changed(i, edge)
            ? edge.withEndpointStatuses(
                sourceDeviceStatus: statusById[edge.sourceDeviceId],
                targetDeviceStatus: statusById[edge.targetDeviceId],
                clearTrafficOnDown: clearTrafficOnDown,
              )
            : edge,
    ];
  }

  bool _isUpdated(int index, TopologyEdgeModel edge) =>
      !identical(edge, state.edges[index]);

  void applyRealtimeStatus(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['id'] ?? data['deviceId']);
    if (id == null) return;
    final idx = state.nodes.indexWhere((n) => n.id == id);
    if (idx < 0) return;
    final updated = state.nodes[idx].copyWith(
      status: data['status'] as String?,
      name: data['name'] as String?,
      ipAddress: data['ipAddress'] as String?,
    );
    final next = List<TopologyNodeModel>.from(state.nodes)..[idx] = updated;
    state = state.copyWith(
      nodes: List<TopologyNodeModel>.unmodifiable(next),
      edges: updated.status == state.nodes[idx].status
          ? null
          : _settleEdges(
              state.edges,
              next,
              (_, e) => e.sourceDeviceId == id || e.targetDeviceId == id,
              clearTrafficOnDown: true,
            ),
    );
  }

  void applyRealtimeHealth(Map<String, dynamic> data) {
    final deviceId = parseIntOrNull(data['deviceId']);
    if (deviceId == null) return;
    final metrics = asJsonMapList(data['metrics']);
    if (metrics.isEmpty) return;

    final nodeIdx = state.nodes.indexWhere((n) => n.id == deviceId);
    final hasConnectedEdge = state.edges.any(
      (e) => e.sourceDeviceId == deviceId || e.targetDeviceId == deviceId,
    );
    if (nodeIdx < 0 && !hasConnectedEdge) return;

    double? cpu;
    double? mem;
    double? deviceInBps;
    double? deviceOutBps;
    final byInterfaceId = <int, ({double? inBps, double? outBps})>{};

    for (final m in metrics) {
      final val = parseDoubleOrNull(m['value']);
      if (val == null || !val.isFinite) continue;
      final name = m['name']?.toString();
      final ifId = parseIntOrNull(m['interfaceId']);
      final isIn = name == 'inBps' || name == 'in_bps';
      final isOut = name == 'outBps' || name == 'out_bps';

      if (ifId == null) {
        if (name == 'cpu_usage') cpu = val.clamp(0.0, 100.0);
        if (name == 'memory_usage') mem = val.clamp(0.0, 100.0);
        if (isIn && val >= 0) deviceInBps = val;
        if (isOut && val >= 0) deviceOutBps = val;
      } else if ((isIn || isOut) && val >= 0) {
        final prev = byInterfaceId[ifId];
        byInterfaceId[ifId] = (
          inBps: isIn ? val : prev?.inBps,
          outBps: isOut ? val : prev?.outBps,
        );
      }
    }

    List<TopologyNodeModel>? nextNodes;
    if (nodeIdx >= 0 && (cpu != null || mem != null)) {
      final updated = List<TopologyNodeModel>.from(state.nodes)
        ..[nodeIdx] = state.nodes[nodeIdx].copyWith(
          cpuPercent: cpu,
          memoryPercent: mem,
        );
      nextNodes = List<TopologyNodeModel>.unmodifiable(updated);
    }

    var edgesChanged = false;
    List<TopologyEdgeModel>? nextEdges;
    final hasDeviceLevelTraffic = deviceInBps != null || deviceOutBps != null;
    if (byInterfaceId.isNotEmpty || hasDeviceLevelTraffic) {
      final isSystemDevice = nodeIdx >= 0 && state.nodes[nodeIdx].isSystem;
      final realLinksForDevice = state.edges
          .where(
            (e) =>
                !e.isVirtualHierarchy &&
                (e.sourceDeviceId == deviceId || e.targetDeviceId == deviceId),
          )
          .toList(growable: false);
      final candidateLinksForDevice = realLinksForDevice.isNotEmpty
          ? realLinksForDevice
          : state.edges
                .where(
                  (e) =>
                      e.sourceDeviceId == deviceId ||
                      e.targetDeviceId == deviceId,
                )
                .toList(growable: false);
      final allowUnboundDeviceTraffic =
          hasDeviceLevelTraffic &&
          (isSystemDevice || candidateLinksForDevice.length == 1);
      final candidateEdgeIds = allowUnboundDeviceTraffic
          ? candidateLinksForDevice.map((e) => e.id).toSet()
          : const <int>{};

      nextEdges = state.edges
          .map((edge) {
            if (edge.sourceDeviceId == deviceId) {
              final ifMatch = edge.sourceInterfaceId != null
                  ? byInterfaceId[edge.sourceInterfaceId!]
                  : null;
              if (ifMatch != null) {
                edgesChanged = true;
                return edge.withTrafficUpdate(
                  inBps: ifMatch.inBps,
                  outBps: ifMatch.outBps,
                  trafficFromSource: true,
                );
              }
              if (candidateEdgeIds.contains(edge.id) &&
                  (edge.sourceInterfaceId == null ||
                      candidateLinksForDevice.length == 1)) {
                edgesChanged = true;
                return edge.withTrafficUpdate(
                  inBps: deviceInBps,
                  outBps: deviceOutBps,
                  trafficFromSource: true,
                );
              }
            }
            if (edge.targetDeviceId == deviceId) {
              final canAcceptTarget =
                  edge.sourceInterfaceId == null || !edge.trafficFromSource;
              final ifMatch = edge.targetInterfaceId != null
                  ? byInterfaceId[edge.targetInterfaceId!]
                  : null;
              if (ifMatch != null && canAcceptTarget) {
                edgesChanged = true;
                return edge.withTrafficUpdate(
                  inBps: ifMatch.inBps,
                  outBps: ifMatch.outBps,
                );
              }
              if (candidateEdgeIds.contains(edge.id) &&
                  canAcceptTarget &&
                  (edge.targetInterfaceId == null ||
                      candidateLinksForDevice.length == 1)) {
                edgesChanged = true;
                return edge.withTrafficUpdate(
                  inBps: deviceInBps,
                  outBps: deviceOutBps,
                );
              }
            }
            return edge;
          })
          .toList(growable: false);
    }

    if (nextNodes != null || edgesChanged) {
      state = state.copyWith(
        nodes: nextNodes,
        edges: edgesChanged
            ? _settleEdges(nextEdges!, state.nodes, _isUpdated)
            : null,
      );
    }
  }

  void applyRealtimeTraffic(Map<String, dynamic> data) {
    final deviceId = parseIntOrNull(data['deviceId']);
    if (deviceId == null) return;
    final rawInterfaces = asJsonMapList(data['interfaces']);
    if (rawInterfaces.isEmpty) return;

    final deviceEdgeCount = state.edges
        .where(
          (e) => e.sourceDeviceId == deviceId || e.targetDeviceId == deviceId,
        )
        .length;

    Map<String, dynamic>? matchEndpoint(int? ifId, String? ifName) {
      final normName = ifName?.trim().toLowerCase();
      for (final item in rawInterfaces) {
        if (ifId != null && parseIntOrNull(item['id']) == ifId) {
          return item;
        }
        if (normName != null &&
            normName.isNotEmpty &&
            item['name'] != null &&
            item['name'].toString().trim().toLowerCase() == normName) {
          return item;
        }
      }
      if (deviceEdgeCount == 1 &&
          rawInterfaces.length == 1 &&
          ifId == null &&
          (normName == null ||
              normName.isEmpty ||
              rawInterfaces.first['name'] == null)) {
        return rawInterfaces.first;
      }
      return null;
    }

    var changed = false;
    final nextEdges = state.edges
        .map((edge) {
          if (edge.sourceDeviceId != deviceId &&
              edge.targetDeviceId != deviceId) {
            return edge;
          }

          if (edge.sourceDeviceId == deviceId) {
            final m = matchEndpoint(
              edge.sourceInterfaceId,
              edge.sourceInterfaceName,
            );
            if (m != null) {
              final nextIn = parseDoubleOrNull(m['inBps']);
              final nextOut = parseDoubleOrNull(m['outBps']);
              changed = true;
              return edge.withTrafficUpdate(
                inBps: nextIn,
                outBps: nextOut,
                sourceInterfaceStatus: m['operStatus']?.toString(),
                sourceInterfaceSpeed: parseDoubleOrNull(m['speed']),
                trafficFromSource:
                    (nextIn != null || nextOut != null) ||
                    edge.trafficFromSource,
              );
            }
          }
          if (edge.targetDeviceId == deviceId) {
            final m = matchEndpoint(
              edge.targetInterfaceId,
              edge.targetInterfaceName,
            );
            if (m != null) {
              final canUpdateTraffic =
                  edge.sourceInterfaceId == null || !edge.trafficFromSource;
              changed = true;
              return edge.withTrafficUpdate(
                inBps: canUpdateTraffic ? parseDoubleOrNull(m['inBps']) : null,
                outBps: canUpdateTraffic
                    ? parseDoubleOrNull(m['outBps'])
                    : null,
                targetInterfaceStatus: m['operStatus']?.toString(),
                targetInterfaceSpeed: parseDoubleOrNull(m['speed']),
              );
            }
          }
          return edge;
        })
        .toList(growable: false);

    if (changed) {
      state = state.copyWith(
        edges: _settleEdges(nextEdges, state.nodes, _isUpdated),
      );
    }
  }

  void applyInterfaceChange(String type, Map<String, dynamic> data) {
    final interfaceId = parseIntOrNull(data['interfaceId']);
    if (interfaceId == null) return;
    final status = type == 'interface:status_change'
        ? data['currentStatus']?.toString()
        : null;
    final speed = parseDoubleOrNull(data['currentSpeed']);
    var changed = false;
    final nextEdges = state.edges
        .map((edge) {
          if (edge.sourceInterfaceId == interfaceId) {
            changed = true;
            return edge.withTrafficUpdate(
              sourceInterfaceStatus: status,
              sourceInterfaceSpeed: speed,
            );
          }
          if (edge.targetInterfaceId == interfaceId) {
            changed = true;
            return edge.withTrafficUpdate(
              targetInterfaceStatus: status,
              targetInterfaceSpeed: speed,
            );
          }
          return edge;
        })
        .toList(growable: false);
    if (changed) {
      state = state.copyWith(
        edges: _settleEdges(
          nextEdges,
          state.nodes,
          _isUpdated,
          clearTrafficOnDown: true,
        ),
      );
    }
  }

  void applyLayoutUpdated(Map<String, dynamic> data) {
    final eventSite = parseIntOrNull(data['siteId']);
    if (eventSite != state.siteId) return;
    final echoUntil = _ownLayoutEchoUntil;
    if (echoUntil != null) {
      _ownLayoutEchoUntil = null;
      if (DateTime.now().isBefore(echoUntil)) return;
    }
    state = state.copyWith(
      remoteLayoutRevision: state.remoteLayoutRevision + 1,
    );
  }
}

final topologyProvider = NotifierProvider<TopologyNotifier, TopologyState>(
  TopologyNotifier.new,
);

/// Calcula coordenadas determinísticas de layout para o grafo de topologia
/// delegando para o motor canônico em `topology/engine/topology_layouts.dart`.
Map<int, TopologyPosition> computeTopologyLayout(
  List<TopologyNodeModel> nodes,
  List<TopologyEdgeModel> edges,
  TopologyLayoutMode mode, {
  Map<int, TopologyPosition> existing = const <int, TopologyPosition>{},
}) {
  if (nodes.isEmpty) return const <int, TopologyPosition>{};
  final output = computeTopologyLayoutOutput(
    nodes: nodes,
    edges: edges,
    mode: TopologyLayoutKind.fromLegacy(mode),
    savedPositions: existing.isEmpty
        ? null
        : offsetsFromTopologyPositions(existing),
    respectSavedPositions: existing.isNotEmpty,
  );
  return Map<int, TopologyPosition>.from(output.toTopologyPositions());
}
