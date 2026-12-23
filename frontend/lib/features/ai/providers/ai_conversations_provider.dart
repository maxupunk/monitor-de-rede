import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/ai/data/ai_repository.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';

// ============================================================================
// AI Conversations (`stores/aiConversations.ts`)
// ============================================================================

@immutable
class AiConversationsState {
  const AiConversationsState({
    this.summaries = const <AiConversationSummary>[],
    this.activeId,
    this.loading = false,
    this.loadError,
    this.saveError,
  });

  final List<AiConversationSummary> summaries;
  final String? activeId;
  final bool loading;

  /// A lista não carregou: diferente de "nenhuma conversa".
  final String? loadError;

  /// A conversa aberta não foi gravada na central.
  final String? saveError;

  AiConversationsState copyWith({
    List<AiConversationSummary>? summaries,
    String? activeId,
    bool clearActiveId = false,
    bool? loading,
    String? loadError,
    bool clearLoadError = false,
    String? saveError,
    bool clearSaveError = false,
  }) {
    return AiConversationsState(
      summaries: summaries ?? this.summaries,
      activeId: clearActiveId ? null : (activeId ?? this.activeId),
      loading: loading ?? this.loading,
      loadError: clearLoadError ? null : (loadError ?? this.loadError),
      saveError: clearSaveError ? null : (saveError ?? this.saveError),
    );
  }
}

class AiConversationsNotifier extends Notifier<AiConversationsState> {
  Future<void> _writeQueue = Future<void>.value();

  /// Id gravado de cada conversa da tela (`conversationKey`): a segunda
  /// gravação de uma conversa nova espera a primeira e encontra o id aqui, em
  /// vez de criar outra.
  final Map<String, String> _idByKey = <String, String>{};

  /// Conversas apagadas nesta sessão: uma gravação atrasada não as recria.
  final Set<String> _removedIds = <String>{};

  /// Muda ao trocar de usuário: o que era do anterior não é gravado no novo.
  int _session = 0;

  @override
  AiConversationsState build() {
    // Uma gravação da conta anterior não pode segurar a fila desta.
    _writeQueue = Future<void>.value();
    _session++;
    _idByKey.clear();
    _removedIds.clear();
    ref.listen(authProvider.select((auth) => auth.user?.id), (previous, next) {
      if (previous == null || previous == next) return;
      _session++;
      _idByKey.clear();
      _removedIds.clear();
      state = const AiConversationsState();
    });
    return const AiConversationsState();
  }

  AiRepository get _repo => ref.read(aiRepositoryProvider);

  /// Uma leitura ou escrita por vez, na ordem em que foram pedidas.
  Future<T> _enqueue<T>(Future<T> Function() task) {
    final result = _writeQueue.then((_) => task());
    _writeQueue = result.then<void>((_) {}, onError: (_) {});
    return result;
  }

  Future<void> fetchAll() async {
    final session = _session;
    state = state.copyWith(loading: true, clearLoadError: true);
    try {
      final list = await _repo.fetchConversations();
      if (!ref.mounted || session != _session) return;
      state = state.copyWith(summaries: list, loading: false);
    } catch (err) {
      if (!ref.mounted || session != _session) return;
      state = state.copyWith(
        loading: false,
        loadError: describeError(
          err,
          fallback: 'Falha ao carregar as conversas.',
        ),
      );
    }
  }

  /// Lê a conversa gravada, depois das gravações pendentes. Não a torna ativa:
  /// quem abre chama [markOpen] ao pôr as mensagens na tela.
  Future<({AiConversationDetail? detail, String? error})> read(
    String id,
  ) async {
    try {
      final detail = await _enqueue(() => _repo.fetchConversation(id));
      return (detail: detail, error: null);
    } catch (err) {
      return (
        detail: null,
        error: describeError(err, fallback: 'Falha ao abrir a conversa.'),
      );
    }
  }

  /// A conversa gravada [id] está na tela sob a chave [conversationKey].
  void markOpen(String id, String conversationKey) {
    _idByKey[conversationKey] = id;
    state = state.copyWith(activeId: id, clearSaveError: true);
  }

  void startNew() {
    state = state.copyWith(clearActiveId: true, clearSaveError: true);
  }

  /// Grava a conversa de forma serializada. O destino é capturado na chamada
  /// para não gravar na conversa errada após uma troca rápida; sem id ainda,
  /// vale o que a chave [conversationKey] tiver recebido quando chegar a vez.
  /// [isOpen] diz se ela ainda é a conversa da tela ao terminar.
  Future<void> persistCurrent(
    List<AiDisplayMessage> messages, {
    String? targetId,
    String? conversationKey,
    bool Function()? isOpen,
  }) {
    final capturedId =
        targetId ?? (conversationKey == null ? state.activeId : null);
    final session = _session;
    return _enqueue(() async {
      if (messages.isEmpty || !ref.mounted || session != _session) return;
      final id = capturedId ?? _idByKey[conversationKey];
      if (id != null && _removedIds.contains(id)) return;
      try {
        final saved = await _write(id, messages);
        if (!ref.mounted || session != _session) return;
        if (conversationKey != null) _idByKey[conversationKey] = saved.id;
        final open = isOpen?.call() ?? state.activeId == id;
        state = state.copyWith(
          activeId: open ? saved.id : null,
          summaries: <AiConversationSummary>[
            saved,
            ...state.summaries.where((s) => s.id != saved.id && s.id != id),
          ],
          clearSaveError: open,
        );
      } catch (err) {
        if (!ref.mounted || session != _session) return;
        if (isOpen?.call() == false) return;
        state = state.copyWith(
          saveError: describeError(
            err,
            fallback: 'Falha ao salvar a conversa.',
          ),
        );
      }
    });
  }

  /// Cria ou atualiza. Uma conversa que sumiu da central (apagada em outra
  /// aba, ou pelo limite de conversas) é gravada de novo: a que está aberta
  /// não se perde.
  Future<AiConversationSummary> _write(
    String? id,
    List<AiDisplayMessage> messages,
  ) async {
    final title = _deriveTitle(messages);
    if (id != null) {
      final current = state.summaries
          .where((s) => s.id == id)
          .map((s) => s.title)
          .firstOrNull;
      try {
        return await _repo.updateConversation(
          id: id,
          title: current?.isNotEmpty == true ? current! : title,
          messages: messages,
        );
      } on ApiException catch (err) {
        if (!err.isNotFound) rethrow;
      }
    }
    return _repo.createConversation(title: title, messages: messages);
  }

  /// Altera uma conversa gravada que não está mais na tela (o resultado de uma
  /// ação confirmada antes da troca de conversa, por exemplo).
  Future<void> updateStored(
    String conversationKey,
    List<AiDisplayMessage> Function(List<AiDisplayMessage>) transform,
  ) {
    final session = _session;
    return _enqueue(() async {
      if (!ref.mounted || session != _session) return;
      final id = _idByKey[conversationKey];
      if (id == null || _removedIds.contains(id)) return;
      try {
        await _rewrite(id, transform: transform);
      } catch (_) {
        // A conversa fica como estava; a ação já tem o resultado na auditoria.
      }
    });
  }

  Future<void> _rewrite(
    String id, {
    String? title,
    List<AiDisplayMessage> Function(List<AiDisplayMessage>)? transform,
  }) async {
    final detail = await _repo.fetchConversation(id);
    final updated = await _repo.updateConversation(
      id: id,
      title: title ?? detail.title,
      messages: transform?.call(detail.messages) ?? detail.messages,
    );
    if (!ref.mounted) return;
    state = state.copyWith(
      summaries: state.summaries
          .map((s) => s.id == id ? updated : s)
          .toList(growable: false),
    );
  }

  /// Renomeia a conversa. Devolve a mensagem de erro, ou nulo se deu certo.
  Future<String?> rename(String id, String newTitle) async {
    try {
      await _enqueue(() => _rewrite(id, title: newTitle.trim()));
      return null;
    } catch (err) {
      return describeError(err, fallback: 'Falha ao renomear a conversa.');
    }
  }

  /// Apaga a conversa. Devolve a mensagem de erro, ou nulo se deu certo.
  Future<String?> remove(String id) async {
    try {
      await _enqueue(() async {
        try {
          await _repo.deleteConversation(id);
        } on ApiException catch (err) {
          // Já apagada em outra aba: o efeito pedido é o mesmo.
          if (!err.isNotFound) rethrow;
        }
        _removedIds.add(id);
      });
      if (!ref.mounted) return null;
      state = state.copyWith(
        summaries: state.summaries
            .where((s) => s.id != id)
            .toList(growable: false),
        clearActiveId: state.activeId == id,
      );
      return null;
    } catch (err) {
      return describeError(err, fallback: 'Falha ao excluir a conversa.');
    }
  }

  String _deriveTitle(List<AiDisplayMessage> messages) {
    for (final m in messages) {
      if (m.role == 'user' && m.content.trim().isNotEmpty) {
        final clean = m.content.trim().replaceAll(RegExp(r'\s+'), ' ');
        return clean.length > 60 ? '${clean.substring(0, 60)}…' : clean;
      }
    }
    return 'Nova conversa';
  }
}

final aiConversationsProvider =
    NotifierProvider<AiConversationsNotifier, AiConversationsState>(
      AiConversationsNotifier.new,
    );

// ============================================================================
// AI Pending Approvals (`stores/aiApprovals.ts`, SSE-driven)
// ============================================================================

@immutable
class AiApprovalsState {
  const AiApprovalsState({
    this.pending = const <AiPendingApproval>[],
    this.resolving = const <String>{},
  });

  final List<AiPendingApproval> pending;
  final Set<String> resolving;

  List<AiPendingApproval> mine(int? userId) {
    if (userId == null) return const <AiPendingApproval>[];
    return pending
        .where((item) => item.userId == userId)
        .toList(growable: false);
  }

  AiApprovalsState copyWith({
    List<AiPendingApproval>? pending,
    Set<String>? resolving,
  }) {
    return AiApprovalsState(
      pending: pending ?? this.pending,
      resolving: resolving ?? this.resolving,
    );
  }
}

class AiApprovalsNotifier extends Notifier<AiApprovalsState> {
  @override
  AiApprovalsState build() => const AiApprovalsState();

  void reset() {
    state = const AiApprovalsState();
  }

  /// O evento vai a todas as telas e o id da chamada (`call_0`) se repete
  /// entre usuários: o pedido é o par usuário + chamada.
  static bool _same(AiPendingApproval item, String callId, int? userId) =>
      item.callId == callId && (userId == null || item.userId == userId);

  /// Um pedido novo com o mesmo id substitui o anterior, como na central: a
  /// tela nunca mostra um resumo e confirma outra ação.
  void applyPending(Map<String, dynamic> data) {
    final item = AiPendingApproval.fromJson(data);
    if (item.callId.isEmpty) return;
    state = state.copyWith(
      pending: List<AiPendingApproval>.unmodifiable(<AiPendingApproval>[
        ...state.pending.where((p) => !_same(p, item.callId, item.userId)),
        item,
      ]),
    );
  }

  void applyResolved(Map<String, dynamic> data) {
    final callId = data['callId']?.toString();
    if (callId == null || callId.isEmpty) return;
    final userId = parseIntOrNull(data['userId']);
    state = state.copyWith(
      pending: state.pending
          .where((item) => !_same(item, callId, userId))
          .toList(growable: false),
    );
  }

  /// Executa o pedido fora do chat. Devolve o resultado da ferramenta ou a
  /// mensagem de erro.
  Future<({Map<String, dynamic>? result, String? error})> confirm(
    String callId,
  ) async {
    Map<String, dynamic>? result;
    final error = await _decide(
      callId,
      () async => result = (await _repo.confirmApproval(callId)).result,
      fallback: 'Falha ao executar a ação.',
    );
    return (result: result, error: error);
  }

  /// Cancela o pedido. Devolve a mensagem de erro, ou nulo se deu certo.
  Future<String?> dismiss(String callId) => _decide(
    callId,
    () => _repo.dismissApproval(callId),
    fallback: 'Falha ao cancelar o pedido.',
  );

  AiRepository get _repo => ref.read(aiRepositoryProvider);

  Future<String?> _decide(
    String callId,
    Future<void> Function() request, {
    required String fallback,
  }) async {
    if (state.resolving.contains(callId)) return null;
    state = state.copyWith(resolving: <String>{...state.resolving, callId});
    String? error;
    var gone = true;
    try {
      await request();
    } catch (err) {
      error = describeError(err, fallback: fallback);
      // Vencido ou decidido em outra tela: não há mais o que decidir aqui.
      gone = err is ApiException && (err.isNotFound || err.statusCode == 409);
    }
    if (!ref.mounted) return error;
    state = state.copyWith(
      resolving: state.resolving.where((id) => id != callId).toSet(),
    );
    if (gone) {
      applyResolved(<String, dynamic>{
        'callId': callId,
        'userId': ref.read(authProvider).user?.id,
      });
    }
    return error;
  }
}

final aiApprovalsProvider =
    NotifierProvider<AiApprovalsNotifier, AiApprovalsState>(
      AiApprovalsNotifier.new,
    );

/// Helper rápido para saber se o usuário atual é o destinatário de aprovações pendentes.
final myAiPendingApprovalsProvider = Provider<List<AiPendingApproval>>((ref) {
  final userId = ref.watch(authProvider).user?.id;
  return ref.watch(aiApprovalsProvider).mine(userId);
});
