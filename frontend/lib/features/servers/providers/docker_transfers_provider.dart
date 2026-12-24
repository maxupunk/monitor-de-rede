import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/docker_transfer_models.dart';
import 'package:netmonitor_app/features/servers/utils/collection_helpers.dart';
import 'package:netmonitor_app/features/servers/utils/docker_transfer_presentation.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';

const int _maxConsoleLines = 4000;
const int _pageSize = 20;

/// A conferência reconstrói o projeto pela Engine dos dois hosts: dá tempo a
/// ela.
const Duration _planTimeout = Duration(minutes: 2);

@immutable
class DockerTransfersState {
  const DockerTransfersState({
    this.items = const <int, DockerTransferView>{},
    this.consoles = const <int, List<String>>{},
    this.busy = const <int>{},
    this.loaded = false,
    this.loading = false,
    this.page = 0,
    this.hasMore = false,
    this.error,
  });

  final Map<int, DockerTransferView> items;
  final Map<int, List<String>> consoles;

  /// Migrações com uma decisão pedida e ainda sem desfecho: a central aceita o
  /// pedido na hora e só publica o novo estado quando a ação termina (parar a
  /// origem pode levar minutos).
  final Set<int> busy;
  final bool loaded;
  final bool loading;
  final int page;
  final bool hasMore;
  final String? error;

  List<DockerTransferView> _sorted(bool Function(DockerTransferView) test) {
    final list = items.values.where(test).toList()
      ..sort((a, b) => b.id.compareTo(a.id));
    return List<DockerTransferView>.unmodifiable(list);
  }

  /// As que pedem atenção: rodando, esperando a decisão, origem guardada.
  List<DockerTransferView> get active =>
      _sorted((t) => dockerTransferStatusMeta(t.status).active);

  /// O histórico: concluídas, desfeitas e que falharam.
  List<DockerTransferView> get past =>
      _sorted((t) => !dockerTransferStatusMeta(t.status).active);

  DockerTransfersState copyWith({
    Map<int, DockerTransferView>? items,
    Map<int, List<String>>? consoles,
    Set<int>? busy,
    bool? loaded,
    bool? loading,
    int? page,
    bool? hasMore,
    String? error,
    bool clearError = false,
  }) => DockerTransfersState(
    items: items ?? this.items,
    consoles: consoles ?? this.consoles,
    busy: busy ?? this.busy,
    loaded: loaded ?? this.loaded,
    loading: loading ?? this.loading,
    page: page ?? this.page,
    hasMore: hasMore ?? this.hasMore,
    error: clearError ? null : (error ?? this.error),
  );
}

/// As migrações entre servidores (ADR 026). O andamento chega só pelo SSE
/// (`docker:transfer`, `docker:transfer-log`); as chamadas HTTP são das ações
/// do operador, da página do histórico e do console aberto sob demanda.
class DockerTransfersNotifier extends Notifier<DockerTransfersState> {
  /// Quantos eventos do SSE já chegaram, e em qual deles cada migração mudou:
  /// é o que diz se o item é mais novo que uma consulta em curso.
  // sessão: só cresce.
  int _liveEvents = 0;
  final Map<int, int> _liveAt = <int, int>{};

  @override
  DockerTransfersState build() {
    _liveAt.clear();
    _deciding.clear();
    // O que terminou com o SSE caído não volta no snapshot da reconexão (o
    // servidor só guarda as ativas): busca uma vez ao reconectar.
    onSseReconnected(ref, () {
      if (state.loaded || state.items.isNotEmpty) fetch();
      for (final transfer in state.active) {
        if (state.consoles.containsKey(transfer.id)) openConsole(transfer.id);
      }
    });
    return const DockerTransfersState();
  }

  ApiClient get _api => ref.read(apiClientProvider);

  /// Primeira página (ou a seguinte, com `more`).
  Future<void> fetch({bool more = false}) async {
    if (state.loading) return;
    final page = more ? state.page + 1 : 1;
    final startedAt = _liveEvents;
    bool newerThanRequest(int id) => (_liveAt[id] ?? 0) > startedAt;
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<Map<String, dynamic>>(
        '/docker/transfers',
        queryParameters: <String, dynamic>{'page': page, 'limit': _pageSize},
      );
      final data = asJsonList(raw['data'], DockerTransferView.fromJson);
      final meta = asJsonMap(raw['meta']);
      final lastPage = parseIntOrNull(meta['lastPage']) ?? page;
      final fetched = <int, DockerTransferView>{
        for (final transfer in data) transfer.id: transfer,
        if (!more) ...await _activeOutsidePage(data, newerThanRequest),
      };
      // A consulta vence, menos sobre o que chegou pelo SSE depois dela.
      final next = <int, DockerTransferView>{
        if (more) ...state.items,
        ...fetched,
        for (final live in state.items.values)
          if (newerThanRequest(live.id)) live.id: live,
      };
      state = state.copyWith(
        items: Map<int, DockerTransferView>.unmodifiable(next),
        // Conferidas agora: uma decisão cujo fim se perdeu não prende o card.
        busy: more ? null : state.busy.intersection(_deciding),
        loaded: true,
        loading: false,
        page: page,
        hasMore: page < lastPage,
      );
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: describeError(err, fallback: 'Erro ao carregar as migrações'),
      );
    }
  }

  /// As ativas em memória que a primeira página não trouxe (uma origem guardada
  /// há tempos): conferidas uma a uma, porque podem ter terminado nesse meio.
  Future<Map<int, DockerTransferView>> _activeOutsidePage(
    List<DockerTransferView> page,
    bool Function(int id) newerThanRequest,
  ) async {
    final inPage = page.map((transfer) => transfer.id).toSet();
    final missing = state.active.where(
      (t) => !inPage.contains(t.id) && !newerThanRequest(t.id),
    );
    final checked = await Future.wait(
      missing.map((known) async {
        try {
          return DockerTransferView.fromJson(
            await _api.get<Map<String, dynamic>>(
              '/docker/transfers/${known.id}',
            ),
          );
        } catch (_) {
          // Sem resposta, vale o último estado conhecido.
          return known;
        }
      }),
    );
    return <int, DockerTransferView>{for (final t in checked) t.id: t};
  }

  /// Confere a migração e devolve o compose e o `.env` propostos.
  Future<DockerTransferPlan> plan(DockerTransferRequest request) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/transfers/plan',
      data: request.toJson(),
      timeout: _planTimeout,
    );
    return DockerTransferPlan.fromJson(raw);
  }

  /// Confere de novo e começa. `retainDays: null` com `keepUntilCleared`
  /// guarda a origem até o operador limpar.
  Future<DockerTransferView> start(
    DockerTransferRequest request, {
    int? retainDays,
    bool keepUntilCleared = false,
    DateTime? scheduledFor,
  }) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/transfers',
      data: <String, dynamic>{
        ...request.toJson(),
        'retainDays': ?retainDays,
        'keepUntilCleared': keepUntilCleared,
        'scheduledFor': ?scheduledFor?.toUtc().toIso8601String(),
      },
      timeout: _planTimeout,
    );
    final transfer = DockerTransferView.fromJson(raw);
    // O SSE pode ter chegado antes desta resposta, e com o andamento já à frente.
    if (!state.items.containsKey(transfer.id)) _applyLive(transfer);
    state = state.copyWith(
      consoles: Map<int, List<String>>.unmodifiable(<int, List<String>>{
        ...state.consoles,
        transfer.id: const <String>[],
      }),
    );
    return transfer;
  }

  /// Pedidos de decisão cuja resposta ainda não voltou.
  final Set<int> _deciding = <int>{};

  Future<void> _decide(int id, String action, [Object? body]) async {
    final startedAt = _liveEvents;
    _deciding.add(id);
    state = state.copyWith(busy: <int>{...state.busy, id});
    try {
      await _api.post<Map<String, dynamic>>(
        '/docker/transfers/$id/$action',
        data: body ?? const <String, dynamic>{},
      );
      // O desfecho pode ter chegado pelo SSE antes desta resposta.
      if ((_liveAt[id] ?? 0) > startedAt) _release(id);
    } catch (_) {
      _release(id);
      rethrow;
    } finally {
      _deciding.remove(id);
    }
    await openConsole(id);
  }

  void _release(int id) {
    if (!state.busy.contains(id)) return;
    state = state.copyWith(busy: <int>{...state.busy}..remove(id));
  }

  /// Derrubar a origem: parada, sem reiniciar sozinha, guardada.
  Future<void> retireSource(
    int id, {
    int? retainDays,
    bool keepUntilCleared = false,
  }) => _decide(id, 'retire-source', <String, dynamic>{
    'retainDays': ?retainDays,
    'keepUntilCleared': keepUntilCleared,
  });

  /// Cancelar uma migração agendada antes de começar.
  Future<void> cancel(int id) => _decide(id, 'cancel');

  /// Cancelar uma migração em andamento: a cópia para e a origem volta.
  Future<void> abort(int id) => _decide(id, 'abort');

  /// Tentar agora o que a central tentaria daqui a pouco.
  Future<void> retryPending(int id) => _decide(id, 'retry');

  /// Parte da origem sumiu: ficar com o destino.
  Future<void> keepTarget(int id) => _decide(id, 'keep-target');

  /// Religar a origem sem a certeza de que o destino parou (termo aceito).
  Future<void> forceSource(int id) =>
      _decide(id, 'force-source', const <String, dynamic>{'acceptRisk': true});

  /// Religar a origem com o destino fora do ar (termo aceito).
  Future<void> reviveSource(int id) =>
      _decide(id, 'revive-source', const <String, dynamic>{'acceptRisk': true});

  /// Encerrar sem limpar um destino que não volta mais.
  Future<void> dropCleanup(int id) => _decide(id, 'drop-cleanup');

  /// Manter as duas no ar e encerrar.
  Future<void> keepBoth(int id) => _decide(id, 'keep-both');

  /// Tirar o destino e religar a origem.
  Future<void> undo(int id) => _decide(id, 'undo');

  /// Remover a origem guardada de vez (o nome digitado confirma).
  Future<void> removeSource(
    int id, {
    required String confirm,
    required bool removeVolumes,
  }) => _decide(id, 'remove-source', <String, dynamic>{
    'confirm': confirm,
    'removeVolumes': removeVolumes,
  });

  /// O compose e o `.env` gravados (só o administrador).
  Future<({String compose, String env})> files(int id) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/docker/transfers/$id/files',
    );
    return (
      compose: (raw['compose'] as String?) ?? '',
      env: (raw['env'] as String?) ?? '',
    );
  }

  /// O que ainda aponta para a origem: monitores de container e o alvo do
  /// deploy contínuo. Consulta sob demanda, ao abrir a decisão.
  Future<DockerTransferFollowers> followers(int id) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/docker/transfers/$id/followers',
    );
    return DockerTransferFollowers.fromJson(raw);
  }

  /// Aponta os monitores e o alvo do deploy para o destino.
  Future<DockerTransferFollowers> repoint(int id) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/transfers/$id/repoint',
    );
    return DockerTransferFollowers.fromJson(raw);
  }

  /// Abre o console: o que já foi gravado, uma vez; o resto vem pelo SSE.
  Future<void> openConsole(int id) async {
    try {
      final raw = await _api.get<Map<String, dynamic>>(
        '/docker/transfers/$id/log',
      );
      final saved = ((raw['log'] as String?) ?? '')
          .split('\n')
          .where((line) => line.isNotEmpty)
          .toList(growable: false);
      state = state.copyWith(
        consoles: Map<int, List<String>>.unmodifiable(<int, List<String>>{
          ...state.consoles,
          // O gravado fica um pouco atrás do que o SSE já mostrou.
          id: mergeConsoleLines(
            saved,
            state.consoles[id] ?? const <String>[],
            _maxConsoleLines,
          ),
        }),
      );
    } catch (_) {
      // Sem o log gravado, o console mostra só o que chegar ao vivo.
      if (!state.consoles.containsKey(id)) {
        state = state.copyWith(
          consoles: Map<int, List<String>>.unmodifiable(<int, List<String>>{
            ...state.consoles,
            id: const <String>[],
          }),
        );
      }
    }
  }

  // ── SSE ────────────────────────────────────────────────────────────────

  void applyTransferPayload(Map<String, dynamic> data) {
    final parsed = DockerTransferView.tryFromJson(data);
    if (parsed != null) _applyLive(parsed);
  }

  void _applyLive(DockerTransferView transfer) {
    _liveAt[transfer.id] = ++_liveEvents;
    if (!_deciding.contains(transfer.id)) _release(transfer.id);
    state = state.copyWith(
      items: Map<int, DockerTransferView>.unmodifiable(
        <int, DockerTransferView>{...state.items, transfer.id: transfer},
      ),
    );
  }

  void applyLinesPayload(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['transferId']);
    if (id == null || data['lines'] is! List) return;
    final current = state.consoles[id];
    if (current == null) return;
    state = state.copyWith(
      consoles: Map<int, List<String>>.unmodifiable(<int, List<String>>{
        ...state.consoles,
        id: appendBounded<String>(
          current,
          asStringList(data['lines']),
          _maxConsoleLines,
        ),
      }),
    );
  }
}

final dockerTransfersProvider =
    NotifierProvider<DockerTransfersNotifier, DockerTransfersState>(
      DockerTransfersNotifier.new,
    );
